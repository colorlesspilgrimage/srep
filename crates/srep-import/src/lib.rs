//! Import / export: native lossless archives, Anki `.apkg`, CSV/TSV/plain text.
//!
//! * `POST /api/import/dry-run` parses an upload, runs the import in a
//!   transaction that is rolled back, and returns an exact report plus a
//!   single-use `importToken`.
//! * `POST /api/import/apply` re-runs the same import for real.
//! * `GET  /api/export` streams an archive or text export.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{json, Value};
use srep_auth::middleware::RequestAuth;
use srep_auth::AppState;
use tempfile::TempPath;
use tokio::io::{AsyncWriteExt, BufWriter};

pub mod anki_read;
pub mod anki_write;
pub mod backup;
pub mod collection;
pub mod csv_io;
pub mod mime;
pub mod native;
pub mod sql;

use anki_read::Warning;
use collection::{apply_collection, read_collection, ApplyOptions, ApplyStats, NoMedia};
use csv_io::{CsvOptions, TextFormat};

const PENDING_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_PENDING: usize = 2;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/import/dry-run", post(import_dry_run))
        .route("/api/import/apply", post(import_apply))
        .route("/api/import/discard", post(import_discard))
        .route("/api/export", get(export_get))
}

// ---------------------------------------------------------------------------
// Pending imports (dry-run -> apply)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Native,
    Apkg,
    Text(TextFormat),
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Native => "native",
            Kind::Apkg => "apkg",
            Kind::Text(TextFormat::Csv) => "csv",
            Kind::Text(_) => "tsv",
        }
    }
}

#[derive(Clone)]
struct ImportParams {
    csv: CsvOptions,
    history: bool,
}

/// An upload spooled to disk. Dropping it deletes the file, so a cancelled
/// request, an evicted preview and a finished apply all clean up after
/// themselves.
struct Spooled {
    path: TempPath,
    len: u64,
}

struct Pending {
    file: Spooled,
    kind: Kind,
    params: ImportParams,
    expires: Instant,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn stash(p: Pending) -> String {
    let token = uuid::Uuid::new_v4().to_string();
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    map.retain(|_, v| v.expires > now);
    while map.len() >= MAX_PENDING {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| v.expires)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(token.clone(), p);
    token
}

/// Run blocking file and hash work without stalling the async worker threads
/// (a large package can take many seconds). On the current-thread runtime used
/// by `#[tokio::test]` it simply runs in place.
pub(crate) fn blocking<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Drop previews that expired without being applied, which also deletes their
/// spooled files, and remove spool files left by an earlier process.
pub fn spawn_janitor() {
    sweep_stale_files(Duration::from_secs(2 * 60 * 60));
    tokio::spawn(async {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            let now = Instant::now();
            let expired: Vec<Pending> = {
                let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                let dead: Vec<String> = map
                    .iter()
                    .filter(|(_, v)| v.expires <= now)
                    .map(|(k, _)| k.clone())
                    .collect();
                dead.iter().filter_map(|k| map.remove(k)).collect()
            };
            drop(expired);
        }
    });
}

/// Delete spool files older than `age` (left behind by a crash or kill).
pub fn sweep_stale_files(age: Duration) {
    let Ok(entries) = std::fs::read_dir(srep_config::import_tmp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|e| e > age);
        if old {
            let path = entry.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
        }
    }
}

fn take_pending(token: &str) -> Option<Pending> {
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let p = map.remove(token)?;
    (p.expires > Instant::now()).then_some(p)
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

struct ImportError {
    status: StatusCode,
    code: String,
    detail: Option<String>,
}

impl ImportError {
    fn new(status: StatusCode, code: &str) -> Self {
        Self {
            status,
            code: code.to_string(),
            detail: None,
        }
    }

    /// Map an internal error to a 4xx when it carries a known validation code.
    fn from_anyhow(e: anyhow::Error) -> Self {
        let msg = format!("{e:#}");
        let known = [
            ("unknown_format", StatusCode::BAD_REQUEST),
            ("unsupported_version", StatusCode::UNPROCESSABLE_ENTITY),
            ("invalid_collection", StatusCode::UNPROCESSABLE_ENTITY),
            ("empty_file", StatusCode::BAD_REQUEST),
            ("invalid_encoding", StatusCode::UNPROCESSABLE_ENTITY),
            ("note_type_not_found", StatusCode::NOT_FOUND),
            ("deck_not_found", StatusCode::NOT_FOUND),
            ("deck_required", StatusCode::BAD_REQUEST),
            ("no_field_columns", StatusCode::BAD_REQUEST),
            ("unknown_column", StatusCode::BAD_REQUEST),
            ("archive_entry_too_large", StatusCode::PAYLOAD_TOO_LARGE),
        ];
        for (code, status) in known {
            if msg.contains(code) {
                return Self {
                    status,
                    code: code.to_string(),
                    detail: Some(msg),
                };
            }
        }
        if msg.contains("invalid_archive")
            || msg.contains("invalid_csv")
            || msg.contains("not a zip")
            || msg.contains("invalid ")
            || msg.contains("missing ")
        {
            return Self {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                code: "invalid_archive".into(),
                detail: Some(msg),
            };
        }
        tracing::error!(error = %msg, "import failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
    }

    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.code });
        if let Some(d) = self.detail {
            body["detail"] = Value::String(d.chars().take(300).collect());
        }
        (self.status, Json(body)).into_response()
    }
}

fn require_auth(req_auth: Option<axum::Extension<RequestAuth>>) -> Option<Response> {
    let ok = matches!(
        &req_auth,
        Some(axum::Extension(auth)) if auth.session_token.is_some() || auth.bearer.is_some()
    );
    (!ok).then(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"unauthorized"})),
        )
            .into_response()
    })
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ImportQuery {
    /// `native`, `apkg`, `csv` or `tsv`; detected from content when omitted.
    format: Option<String>,
    #[serde(alias = "deck_id")]
    deck_id: Option<String>,
    #[serde(alias = "note_type_id")]
    note_type_id: Option<String>,
    header: Option<bool>,
    columns: Option<String>,
    /// Import Anki review history (default true).
    history: Option<bool>,
}

/// Stream the request body into a file in the import temp directory, enforcing
/// `SREP_IMPORT_MAX_BYTES` as it goes. Nothing is held in memory beyond one
/// write buffer, so a 200 MB upload costs the same RAM as a 1 KB one. The
/// first bytes are returned for format detection. If the client goes away the
/// future is dropped and the half-written file is deleted with it.
async fn spool_body(
    state: &AppState,
    headers: &HeaderMap,
    mut body: Body,
) -> Result<(Spooled, Vec<u8>), Response> {
    let limit = state.config.import_max_bytes;
    let too_large = || {
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"error":"payload_too_large"})),
        )
            .into_response()
    };
    let internal = |e: std::io::Error| {
        tracing::error!(error = %e, "could not spool the upload to disk");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"internal_error"})),
        )
            .into_response()
    };
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| n > limit)
    {
        return Err(too_large());
    }
    let dir = srep_config::import_tmp_dir();
    tokio::fs::create_dir_all(&dir).await.map_err(internal)?;
    let (file, path) = tempfile::Builder::new()
        .prefix("upload-")
        .tempfile_in(&dir)
        .map_err(internal)?
        .into_parts();
    let mut out = BufWriter::with_capacity(1 << 20, tokio::fs::File::from_std(file));
    let mut head: Vec<u8> = Vec::with_capacity(HEAD_BYTES);
    let mut len = 0u64;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"upload_interrupted"})),
            )
                .into_response()
        })?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        len += data.len() as u64;
        if len > limit {
            return Err(too_large());
        }
        if head.len() < HEAD_BYTES {
            let take = (HEAD_BYTES - head.len()).min(data.len());
            head.extend_from_slice(&data[..take]);
        }
        out.write_all(&data).await.map_err(internal)?;
    }
    out.flush().await.map_err(internal)?;
    Ok((Spooled { path, len }, head))
}

const HEAD_BYTES: usize = 4096;

fn detect_kind(
    path: &Path,
    head: &[u8],
    query: &ImportQuery,
    headers: &HeaderMap,
) -> Result<Kind, ImportError> {
    let unknown = || ImportError::new(StatusCode::BAD_REQUEST, "unknown_format");
    match query.format.as_deref() {
        Some("native") => return Ok(Kind::Native),
        Some("apkg") => return Ok(Kind::Apkg),
        Some("csv") => return Ok(Kind::Text(TextFormat::Csv)),
        Some("tsv") | Some("text") => return Ok(Kind::Text(TextFormat::Tsv)),
        Some(_) => return Err(unknown()),
        None => {}
    }
    if head.len() >= 4 && &head[0..2] == b"PK" {
        let file = File::open(path).map_err(|_| unknown())?;
        let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|_| unknown())?;
        if zip.by_name("manifest.json").is_ok() {
            return Ok(Kind::Native);
        }
        for name in [
            "collection.anki21b",
            "collection.anki21",
            "collection.anki2",
        ] {
            if zip.by_name(name).is_ok() {
                return Ok(Kind::Apkg);
            }
        }
        return Err(unknown());
    }
    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    if ctype.contains("tab-separated") || ctype.contains("tsv") {
        return Ok(Kind::Text(TextFormat::Tsv));
    }
    if ctype.contains("csv") {
        return Ok(Kind::Text(TextFormat::Csv));
    }
    if ctype.starts_with("text/") || ctype.is_empty() {
        let line = head.split(|b| *b == b'\n').next().unwrap_or(head);
        if std::str::from_utf8(head).is_err() && head.len() < HEAD_BYTES {
            return Err(unknown());
        }
        let tabs = line.iter().filter(|b| **b == b'\t').count();
        let commas = line.iter().filter(|b| **b == b',').count();
        if tabs == 0 && commas == 0 {
            return Err(unknown());
        }
        return Ok(Kind::Text(if tabs >= commas {
            TextFormat::Tsv
        } else {
            TextFormat::Csv
        }));
    }
    Err(unknown())
}

struct Outcome {
    stats: ApplyStats,
    warnings: Vec<Warning>,
    extra_conflicts: Vec<(&'static str, String, u32)>,
}

async fn run_import(
    state: &AppState,
    path: &Path,
    kind: Kind,
    params: &ImportParams,
    dry_run: bool,
) -> Result<Outcome, ImportError> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let entry_limit = state.config.import_max_bytes.saturating_mul(4);
    let media_limit = state.config.media_max_bytes;
    let media_dir = state.config.media_dir.as_path();
    let map = ImportError::from_anyhow;
    // Built-in presets and note types are created lazily by the library
    // screens. An import that is the first thing done on a new server (API
    // use, or a script) would otherwise fail its foreign keys.
    srep_domain::store::DomainStore::new(&state.db)
        .ensure_seeded()
        .await
        .map_err(map)?;
    match kind {
        Kind::Native => {
            let mut parsed = {
                let path = path.to_path_buf();
                tokio::task::spawn_blocking(move || {
                    native::parse(File::open(path)?, entry_limit, media_limit)
                })
                .await
                .map_err(|e| map(e.into()))?
                .map_err(map)?
            };
            let mut warnings = Vec::new();
            if !parsed.missing_media.is_empty() {
                warnings.push(Warning {
                    code: "media_missing_in_export",
                    message: "The export was created with media files missing on disk.".into(),
                    count: parsed.missing_media.len() as u32,
                });
            }
            let stats = apply_collection(
                &state.db,
                media_dir,
                &parsed.collection,
                &mut parsed.media,
                ApplyOptions {
                    dry_run,
                    history: true,
                    allow_svg: true,
                },
            )
            .await
            .map_err(map)?;
            Ok(Outcome {
                stats,
                warnings,
                extra_conflicts: Vec::new(),
            })
        }
        Kind::Apkg => {
            let limits = anki_read::Limits {
                entry: entry_limit,
                media: media_limit,
            };
            // Any failure while reading the package is a bad upload, not a server fault.
            let file = File::open(path).map_err(|e| map(e.into()))?;
            let tmp_dir = srep_config::import_tmp_dir();
            let mut parsed = anki_read::parse(file, limits, &tmp_dir, now_ms)
                .await
                .map_err(|e| {
                    let err = ImportError::from_anyhow(e);
                    if err.status == StatusCode::INTERNAL_SERVER_ERROR {
                        ImportError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_collection")
                    } else {
                        err
                    }
                })?;
            let mut warnings = std::mem::take(&mut parsed.warnings);
            if !params.history && !parsed.collection.reviews.is_empty() {
                // Card state was still derived from FSRS replay of the history;
                // only the review_log rows themselves are left out.
                warnings.push(Warning {
                    code: "history_not_imported",
                    message: "Review history was not imported (history=false); card scheduling was still derived from it.".into(),
                    count: parsed.collection.reviews.len() as u32,
                });
            }
            let stats = apply_collection(
                &state.db,
                media_dir,
                &parsed.collection,
                &mut parsed.media,
                ApplyOptions {
                    dry_run,
                    history: params.history,
                    allow_svg: false,
                },
            )
            .await
            .map_err(map)?;
            Ok(Outcome {
                stats,
                warnings,
                extra_conflicts: Vec::new(),
            })
        }
        Kind::Text(format) => {
            let bytes = tokio::fs::read(path).await.map_err(|e| map(e.into()))?;
            let parsed = csv_io::parse(&state.db, &bytes, format, &params.csv, now_ms)
                .await
                .map_err(map)?;
            let mut extra = Vec::new();
            if parsed.skipped_duplicates > 0 {
                extra.push((
                    "duplicate_rows",
                    "Rows whose first field matches an existing or earlier note were skipped."
                        .to_string(),
                    parsed.skipped_duplicates,
                ));
            }
            let mut warnings = Vec::new();
            if parsed.skipped_empty > 0 {
                warnings.push(Warning {
                    code: "empty_rows_skipped",
                    message: "Rows with no field content were skipped.".into(),
                    count: parsed.skipped_empty,
                });
            }
            if parsed.skipped_invalid > 0 {
                warnings.push(Warning {
                    code: "invalid_rows_skipped",
                    message: "Rows with oversized fields or an invalid deck path were skipped."
                        .into(),
                    count: parsed.skipped_invalid,
                });
            }
            let stats = apply_collection(
                &state.db,
                media_dir,
                &parsed.collection,
                &mut NoMedia,
                ApplyOptions {
                    dry_run,
                    history: false,
                    allow_svg: false,
                },
            )
            .await
            .map_err(map)?;
            Ok(Outcome {
                stats,
                warnings,
                extra_conflicts: extra,
            })
        }
    }
}

fn warnings_json(ws: &[Warning]) -> Value {
    Value::Array(
        ws.iter()
            .map(|w| json!({"code": w.code, "message": w.message, "count": w.count}))
            .collect(),
    )
}

fn conflicts_json(o: &Outcome) -> Value {
    let s = &o.stats;
    let mut out: Vec<Value> = Vec::new();
    let mut add = |kind: &str, message: &str, count: u32| {
        if count > 0 {
            out.push(json!({"kind": kind, "message": message, "count": count}));
        }
    };
    add(
        "duplicate_notes",
        "Notes that already exist (same GUID) are skipped.",
        s.skipped_notes,
    );
    add(
        "deck_merged",
        "Decks with an existing path are merged into the existing deck.",
        s.merged_decks,
    );
    add(
        "preset_reused",
        "Presets matching an existing preset by id or name reuse the existing one.",
        s.reused_presets,
    );
    add(
        "note_type_renamed",
        "Note types whose name is taken by a different layout are imported with an \"(imported)\" suffix.",
        s.renamed_note_types,
    );
    add(
        "duplicate_cards",
        "Cards already present for a note/template are skipped.",
        s.skipped_cards,
    );
    for (kind, message, count) in &o.extra_conflicts {
        add(kind, message, *count);
    }
    Value::Array(out)
}

fn would_import(s: &ApplyStats) -> Value {
    json!({
        "presets": s.presets,
        "noteTypes": s.note_types,
        "decks": s.decks,
        "notes": s.notes,
        "cards": s.cards,
        "reviews": s.reviews,
        "media": s.media,
    })
}

async fn import_dry_run(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Query(query): Query<ImportQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    let (file, head) = match spool_body(&state, &headers, body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if file.len == 0 {
        return ImportError::new(StatusCode::BAD_REQUEST, "empty_file").into_response();
    }
    let kind = match detect_kind(&file.path, &head, &query, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let params = ImportParams {
        csv: CsvOptions {
            deck_id: query.deck_id.clone(),
            note_type_id: query.note_type_id.clone(),
            header: query.header,
            columns: query.columns.clone(),
        },
        history: query.history.unwrap_or(true),
    };
    let outcome = match run_import(&state, &file.path, kind, &params, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let token = stash(Pending {
        file,
        kind,
        params,
        expires: Instant::now() + PENDING_TTL,
    });
    let s = &outcome.stats;
    let summary = format!(
        "{} import: {} notes, {} cards, {} decks, {} reviews, {} media would be added.",
        kind.label(),
        s.notes,
        s.cards,
        s.decks,
        s.reviews,
        s.media
    );
    (
        StatusCode::OK,
        Json(json!({
            "report": {
                "format": kind.label(),
                "summary": summary,
                "warnings": warnings_json(&outcome.warnings),
                "conflicts": conflicts_json(&outcome),
                "wouldImport": would_import(s),
                "importToken": token,
            }
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyBody {
    import_token: String,
}

async fn import_apply(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Json(body): Json<ApplyBody>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    if body.import_token.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"bad_token"}))).into_response();
    }
    let Some(pending) = take_pending(&body.import_token) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"unknown_or_expired_token"})),
        )
            .into_response();
    };
    let Pending {
        file, kind, params, ..
    } = pending;
    let result = run_import(&state, &file.path, kind, &params, false).await;
    // The spooled upload is single use: it goes as soon as the import ends.
    drop(file);
    match result {
        Ok(o) => Json(json!({
            "ok": true,
            "imported": would_import(&o.stats),
            "skipped": {
                "notes": o.stats.skipped_notes,
                "cards": o.stats.skipped_cards,
                "reviews": o.stats.skipped_reviews,
                "media": o.stats.skipped_media,
            },
            "warnings": warnings_json(&o.warnings),
        }))
        .into_response(),
        Err(e) => e.into_response(),
    }
}

/// Throw away a previewed upload now instead of waiting for it to expire, so a
/// large file does not sit on the server's disk for 30 minutes. Idempotent.
async fn import_discard(
    req_auth: Option<axum::Extension<RequestAuth>>,
    Json(body): Json<ApplyBody>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    drop(take_pending(&body.import_token));
    Json(json!({"ok": true})).into_response()
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
    #[serde(alias = "deckId")]
    deck_id: Option<String>,
}

async fn export_get(
    State(state): State<AppState>,
    req_auth: Option<axum::Extension<RequestAuth>>,
    Query(query): Query<ExportQuery>,
) -> Response {
    if let Some(resp) = require_auth(req_auth) {
        return resp;
    }
    let format = query.format.as_deref().unwrap_or("native");
    if !["native", "apkg", "csv", "tsv", "text"].contains(&format) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"bad_format"}))).into_response();
    }
    if let Some(id) = &query.deck_id {
        if srep_domain::core::validation::parse_id(id).is_none() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"bad_request"})),
            )
                .into_response();
        }
    }
    let col = match read_collection(&state.db, query.deck_id.as_deref()).await {
        Ok(c) => c,
        Err(e) if e.to_string() == "deck_not_found" => {
            return (StatusCode::NOT_FOUND, Json(json!({"error":"not_found"}))).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "export read failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"internal_error"})),
            )
                .into_response();
        }
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let media_dir = state.config.media_dir.clone();
    let internal = |e: anyhow::Error| {
        tracing::error!(error = %e, "export failed");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"internal_error"})),
        )
            .into_response()
    };
    // Archives are built in a temporary file and streamed from it, so exporting
    // a large library costs one read buffer, not the size of the archive.
    let file_body = |file: std::fs::File| -> Result<(Body, u64), std::io::Error> {
        let len = file.metadata()?.len();
        let stream = tokio_util::io::ReaderStream::with_capacity(
            tokio::fs::File::from_std(file),
            256 * 1024,
        );
        Ok((Body::from_stream(stream), len))
    };
    let (content_type, filename, body, len, missing): (&str, &str, Body, Option<u64>, usize) =
        match format {
            "native" => {
                let dialect = state.db.dialect();
                let res = tokio::task::spawn_blocking(
                    move || -> anyhow::Result<(std::fs::File, usize)> {
                        let mut tmp = tempfile::tempfile()?;
                        let missing =
                            native::write_archive(&mut tmp, &col, &media_dir, now_ms, dialect)?;
                        use std::io::Seek;
                        tmp.rewind()?;
                        Ok((tmp, missing.len()))
                    },
                )
                .await;
                match res {
                    Ok(Ok((file, m))) => match file_body(file) {
                        Ok((b, len)) => ("application/zip", "srep-export.zip", b, Some(len), m),
                        Err(e) => return internal(e.into()),
                    },
                    Ok(Err(e)) => return internal(e),
                    Err(e) => return internal(e.into()),
                }
            }
            "apkg" => match anki_write::export(&col, &media_dir, now_ms).await {
                Ok(exp) => {
                    let missing = exp.missing_media.len();
                    // Open it, then let the temp file's name go: the open handle
                    // keeps the data readable until the response is sent.
                    let opened = std::fs::File::open(exp.file.path());
                    drop(exp);
                    match opened.and_then(file_body) {
                        Ok((b, len)) => (
                            "application/octet-stream",
                            "export.apkg",
                            b,
                            Some(len),
                            missing,
                        ),
                        Err(e) => return internal(e.into()),
                    }
                }
                Err(e) => return internal(e),
            },
            other => {
                let (fmt, ctype, name) = match other {
                    "csv" => (TextFormat::Csv, "text/csv; charset=utf-8", "export.csv"),
                    "tsv" => (
                        TextFormat::Tsv,
                        "text/tab-separated-values; charset=utf-8",
                        "export.tsv",
                    ),
                    _ => (TextFormat::Text, "text/plain; charset=utf-8", "export.txt"),
                };
                match csv_io::export(&col, fmt) {
                    Ok(b) => {
                        let len = b.len() as u64;
                        (ctype, name, Body::from(b), Some(len), 0)
                    }
                    Err(e) => return internal(e),
                }
            }
        };
    let mut resp = Response::new(body);
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Some(len) = len {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")).unwrap(),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if missing > 0 {
        h.insert(
            "x-srep-missing-media",
            HeaderValue::from_str(&missing.to_string()).unwrap(),
        );
    }
    resp
}
