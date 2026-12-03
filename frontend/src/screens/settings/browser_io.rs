//! Browser file glue for the Settings panes: downloading a response as a
//! file, saving generated text, picking an upload from a file input, streaming
//! an upload with progress, and the clipboard.
//!
//! Like `webauthn.rs`, this is a small inline JS module so that Rust only sees
//! strings and plain numbers. Files are never read into WASM memory: the
//! browser streams the picked `File` straight from disk in the upload, and a
//! download is handed to the browser as a `Blob`.

use serde::Deserialize;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = r#"
let activeUpload = null;

function saveBlob(blob, filename) {
  const href = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = href;
  link.download = filename;
  link.rel = 'noopener';
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(href), 60000);
}

export async function downloadFrom(url) {
  let response;
  try {
    response = await fetch(url, { credentials: 'same-origin' });
  } catch (_) {
    return JSON.stringify({ ok: false, status: 0 });
  }
  if (!response.ok) {
    let code = '';
    try {
      code = (await response.json()).error || '';
    } catch (_) {}
    return JSON.stringify({ ok: false, status: response.status, code });
  }
  let blob;
  try {
    blob = await response.blob();
  } catch (_) {
    return JSON.stringify({ ok: false, status: 0 });
  }
  const disposition = response.headers.get('content-disposition') || '';
  const named = /filename="?([^";]+)"?/.exec(disposition);
  const filename = named ? named[1] : 'srep-export';
  const missing = Number(response.headers.get('x-srep-missing-media') || 0);
  saveBlob(blob, filename);
  return JSON.stringify({ ok: true, status: response.status, filename, size: blob.size, missing });
}

export function saveText(text, filename) {
  saveBlob(new Blob([text], { type: 'text/plain;charset=utf-8' }), filename);
}

export async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_) {}
  try {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    const done = document.execCommand('copy');
    area.remove();
    return done;
  } catch (_) {
    return false;
  }
}

export function pickedFile(inputId) {
  const input = document.getElementById(inputId);
  const file = input && input.files && input.files[0];
  return file ? JSON.stringify({ name: file.name, size: file.size }) : '';
}

export function clearPickedFile(inputId) {
  const input = document.getElementById(inputId);
  if (input) {
    input.value = '';
  }
}

// Streams the picked file as the raw request body. Resolves (never rejects)
// with {status, body}; status 0 means the network failed, -1 that the person
// cancelled.
export function uploadPicked(inputId, url, csrf, onProgress) {
  const input = document.getElementById(inputId);
  const file = input && input.files && input.files[0];
  return new Promise((resolve) => {
    if (!file) {
      resolve(JSON.stringify({ status: 0, body: '' }));
      return;
    }
    const xhr = new XMLHttpRequest();
    activeUpload = xhr;
    xhr.open('POST', url);
    xhr.setRequestHeader('x-srep-csrf', csrf);
    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable) {
        onProgress(event.loaded, event.total);
      }
    };
    const finish = (status, body) => {
      if (activeUpload === xhr) {
        activeUpload = null;
      }
      resolve(JSON.stringify({ status, body }));
    };
    xhr.onload = () => finish(xhr.status, xhr.responseText || '');
    xhr.onerror = () => finish(0, '');
    xhr.ontimeout = () => finish(0, '');
    xhr.onabort = () => finish(-1, '');
    xhr.send(file);
  });
}

export function cancelUpload() {
  if (activeUpload) {
    activeUpload.abort();
  }
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = downloadFrom)]
    async fn download_from(url: &str) -> JsValue;

    #[wasm_bindgen(js_name = saveText)]
    fn save_text(text: &str, filename: &str);

    #[wasm_bindgen(js_name = copyText)]
    async fn copy_text(text: &str) -> JsValue;

    #[wasm_bindgen(js_name = pickedFile)]
    fn picked_file(input_id: &str) -> String;

    #[wasm_bindgen(js_name = clearPickedFile)]
    fn clear_picked_file(input_id: &str);

    #[wasm_bindgen(js_name = uploadPicked)]
    async fn upload_picked(
        input_id: &str,
        url: &str,
        csrf: &str,
        on_progress: &js_sys::Function,
    ) -> JsValue;

    #[wasm_bindgen(js_name = cancelUpload)]
    fn cancel_upload();
}

/// Outcome of [`download`].
#[derive(Debug, Deserialize)]
pub struct Downloaded {
    pub ok: bool,
    pub status: u16,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub size: f64,
    #[serde(default)]
    pub missing: u32,
}

/// Fetch `url` with the session cookie and hand the response to the browser as
/// a file download (named by `Content-Disposition`). Never fails: a network or
/// HTTP error comes back as `ok: false`.
pub async fn download(url: &str) -> Downloaded {
    let text = download_from(url).await.as_string().unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(Downloaded {
        ok: false,
        status: 0,
        code: String::new(),
        filename: String::new(),
        size: 0.0,
        missing: 0,
    })
}

/// Offer `text` as a `.txt` download.
pub fn save_text_file(text: &str, filename: &str) {
    save_text(text, filename);
}

/// Copy to the clipboard; `false` when the browser refused.
pub async fn copy_to_clipboard(text: &str) -> bool {
    copy_text(text).await.as_bool().unwrap_or(false)
}

/// The file currently chosen in `<input type="file" id=input_id>`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct PickedFile {
    pub name: String,
    pub size: f64,
}

pub fn current_file(input_id: &str) -> Option<PickedFile> {
    serde_json::from_str(&picked_file(input_id)).ok()
}

pub fn clear_file(input_id: &str) {
    clear_picked_file(input_id);
}

/// Result of [`upload`].
#[derive(Debug)]
pub struct Uploaded {
    /// HTTP status, `0` for a network failure, `-1` when cancelled.
    pub status: i32,
    pub body: String,
}

#[derive(Deserialize)]
struct RawUpload {
    status: i32,
    #[serde(default)]
    body: String,
}

/// POST the chosen file as the raw request body with the CSRF header,
/// reporting `(bytes_sent, bytes_total)` while it goes.
pub async fn upload(
    input_id: &str,
    url: &str,
    csrf: &str,
    on_progress: impl FnMut(f64, f64) + 'static,
) -> Uploaded {
    let closure = Closure::wrap(Box::new(on_progress) as Box<dyn FnMut(f64, f64)>);
    let result = upload_picked(input_id, url, csrf, closure.as_ref().unchecked_ref()).await;
    drop(closure);
    let raw: RawUpload =
        serde_json::from_str(&result.as_string().unwrap_or_default()).unwrap_or(RawUpload {
            status: 0,
            body: String::new(),
        });
    Uploaded {
        status: raw.status,
        body: raw.body,
    }
}

/// Abort the upload in flight, if any.
pub fn abort_upload() {
    cancel_upload();
}

/// `2025-01-31 14:05` (UTC), now.
pub fn now_label() -> String {
    let iso = String::from(js_sys::Date::new_0().to_iso_string());
    iso.chars().take(16).collect::<String>().replace('T', " ")
}
