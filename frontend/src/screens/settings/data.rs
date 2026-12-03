//! Settings → Data: export the library, import a file (preview first, then
//! apply), and where to find the command-line backup.
//!
//! Everything here is a thin client over `/api/export`, `/api/import/dry-run`
//! and `/api/import/apply` (see `docs/import-export.md`). The server does the
//! parsing and de-duplication; this pane only picks the file, passes the
//! options the API has, and reports what came back.

use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;
use serde_json::json;

use super::browser_io::{self, PickedFile};
use crate::api;

const IMPORT_INPUT_ID: &str = "data-import-file";
/// Above this the pane warns that the server holds the whole file in memory.
const LARGE_FILE_BYTES: f64 = 50.0 * 1024.0 * 1024.0;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// `1.4 MB`, `812 KB`, `37 B`.
fn human_size(bytes: f64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes.max(0.0);
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", value as u64)
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeckOption {
    id: String,
    path: String,
    #[serde(default)]
    archived_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct DeckListReply {
    decks: Vec<DeckOption>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CsrfReply {
    csrf_token: String,
}

fn deck_options(select: RwSignal<String>, decks: Vec<DeckOption>) -> impl IntoView {
    decks
        .into_iter()
        .map(|deck| {
            let id = deck.id.clone();
            let label = if deck.archived_at.is_some() {
                format!("{} (archived)", deck.path)
            } else {
                deck.path.clone()
            };
            view! {
                <option value=deck.id.clone() selected=move || select.get() == id>
                    {label}
                </option>
            }
        })
        .collect_view()
}

// ---------------------------------------------------------------------------
// Pane
// ---------------------------------------------------------------------------

#[component]
pub fn DataPane() -> impl IntoView {
    let decks = RwSignal::new(Vec::<DeckOption>::new());
    let decks_failed = RwSignal::new(false);

    spawn_local(async move {
        match api::get_json::<DeckListReply>("/api/decks").await {
            Ok(reply) => {
                let mut list = reply.decks;
                list.sort_by_key(|d| d.path.to_lowercase());
                decks.set(list);
            }
            Err(_) => decks_failed.set(true),
        }
    });

    view! {
        <div class="settings-pane data-pane" aria-label="Data">
            <h2>"Data"</h2>
            <p class="tui-dim">
                "Your library lives on the server that runs srep. Download a copy of it, bring in cards from another app, or take a full backup."
            </p>
            <ExportSection decks=decks decks_failed=decks_failed />
            <ImportSection decks=decks decks_failed=decks_failed />
            <BackupSection />
        </div>
    }
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

struct ExportFormat {
    id: &'static str,
    title: &'static str,
    blurb: &'static str,
}

const EXPORT_FORMATS: [ExportFormat; 5] = [
    ExportFormat {
        id: "native",
        title: "srep archive (.zip)",
        blurb: "Decks, notes, cards, scheduling, review history and media. Imports back into srep without loss, so use it to move to another server.",
    },
    ExportFormat {
        id: "apkg",
        title: "Anki package (.apkg)",
        blurb: "Decks, notes, scheduling, review history and media, for Anki.",
    },
    ExportFormat {
        id: "csv",
        title: "CSV (.csv)",
        blurb: "One row per note for a spreadsheet: guid, note type, deck, tags, then the fields. No scheduling or media.",
    },
    ExportFormat {
        id: "tsv",
        title: "Tab-separated (.tsv)",
        blurb: "The same columns as CSV, separated by tabs.",
    },
    ExportFormat {
        id: "text",
        title: "Plain text (.txt)",
        blurb: "Anki-style text: one note per line, fields then tags, tab-separated, no header.",
    },
];

#[derive(Clone)]
struct ExportNotice {
    ok: bool,
    text: String,
    warning: Option<String>,
}

fn export_error(status: u16, code: &str) -> String {
    match (status, code) {
        (0, _) => "The server did not answer. Check your connection and try again.".to_string(),
        (401, _) => "You are signed out. Log in again, then retry.".to_string(),
        (404, _) => "That deck no longer exists. Pick another scope.".to_string(),
        _ => format!("The export failed (HTTP {status}). Try again."),
    }
}

#[component]
fn ExportSection(decks: RwSignal<Vec<DeckOption>>, decks_failed: RwSignal<bool>) -> impl IntoView {
    let scope = RwSignal::new(String::new());
    let running = RwSignal::new(None::<&'static str>);
    let notice = RwSignal::new(None::<ExportNotice>);

    let run = move |format: &'static str| {
        if running.get_untracked().is_some() {
            return;
        }
        running.set(Some(format));
        notice.set(None);
        let mut url = format!("/api/export?format={format}");
        let deck = scope.get_untracked();
        if !deck.is_empty() {
            url.push_str("&deck_id=");
            url.push_str(&deck);
        }
        spawn_local(async move {
            let done = browser_io::download(&url).await;
            running.set(None);
            notice.set(Some(if done.ok {
                ExportNotice {
                    ok: true,
                    text: format!("Downloaded {} ({}).", done.filename, human_size(done.size)),
                    warning: (done.missing > 0).then(|| {
                        format!(
                            "{} missing on the server, so not in the file.",
                            plural(done.missing, "media file was", "media files were")
                        )
                    }),
                }
            } else {
                ExportNotice {
                    ok: false,
                    text: export_error(done.status, &done.code),
                    warning: None,
                }
            }));
        });
    };

    view! {
        <h3>"Export"</h3>
        <p class="tui-dim">
            "Download your cards as a file. Pick one deck to export just that deck and its sub-decks."
        </p>
        <label class="data-scope">
            "Decks to export"
            <select
                prop:value=move || scope.get()
                disabled=move || running.get().is_some()
                on:change=move |event| scope.set(event_target_value(&event))
            >
                <option value="" selected=move || scope.get().is_empty()>"All decks"</option>
                {move || deck_options(scope, decks.get())}
            </select>
        </label>
        {move || {
            decks_failed
                .get()
                .then(|| view! { <p class="tui-dim">"Could not load your decks, so only the whole library can be exported."</p> })
        }}
        <ul class="data-list" aria-label="Export formats">
            {EXPORT_FORMATS
                .iter()
                .map(|format| {
                    let id = format.id;
                    view! {
                        <li class="data-row">
                            <div class="data-main">
                                <strong>{format.title}</strong>
                                <span class="tui-dim">{format.blurb}</span>
                            </div>
                            <div class="data-actions">
                                <button
                                    type="button"
                                    class="browse-btn"
                                    aria-label=format!("Download {}", format.title)
                                    disabled=move || running.get().is_some()
                                    on:click=move |_| run(id)
                                >
                                    {move || if running.get() == Some(id) { "Preparing…" } else { "Download" }}
                                </button>
                            </div>
                        </li>
                    }
                })
                .collect_view()}
        </ul>
        <div aria-live="polite">
            {move || {
                notice.get().map(|n| {
                    let class = if n.ok { "settings-ok" } else { "error" };
                    let role = if n.ok { "status" } else { "alert" };
                    view! {
                        <p class=class role=role>{n.text}</p>
                        {n.warning.map(|w| view! { <p class="settings-warn">{w}</p> })}
                    }
                })
            }}
        </div>
    }
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    /// `.zip`: the server tells an srep archive from an Anki package.
    Zip,
    /// `.apkg` / `.colpkg`
    Anki,
    Csv,
    Tsv,
    /// `.txt`: Anki-style plain text (tab-separated, no header).
    Text,
    Other,
}

impl FileKind {
    fn of(name: &str) -> Self {
        let lower = name.to_lowercase();
        let ext = lower.rsplit_once('.').map_or("", |(_, ext)| ext);
        match ext {
            "zip" => Self::Zip,
            "apkg" | "colpkg" => Self::Anki,
            "csv" => Self::Csv,
            "tsv" => Self::Tsv,
            "txt" => Self::Text,
            _ => Self::Other,
        }
    }

    fn is_table(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv | Self::Text)
    }

    /// The `format` query value; archives are left to the server to detect.
    fn format_param(self) -> Option<&'static str> {
        match self {
            Self::Anki => Some("apkg"),
            Self::Csv => Some("csv"),
            Self::Tsv | Self::Text => Some("tsv"),
            Self::Zip | Self::Other => None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Counts {
    presets: u32,
    note_types: u32,
    decks: u32,
    notes: u32,
    cards: u32,
    reviews: u32,
    media: u32,
}

impl Counts {
    fn total(&self) -> u32 {
        self.presets
            + self.note_types
            + self.decks
            + self.notes
            + self.cards
            + self.reviews
            + self.media
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Warning {
    message: String,
    count: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Conflict {
    message: String,
    count: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Report {
    format: String,
    warnings: Vec<Warning>,
    conflicts: Vec<Conflict>,
    would_import: Counts,
    import_token: String,
}

#[derive(Debug, Deserialize)]
struct DryRunReply {
    report: Report,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Skipped {
    notes: u32,
    cards: u32,
    reviews: u32,
    media: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Applied {
    imported: Counts,
    skipped: Skipped,
    warnings: Vec<Warning>,
}

#[derive(Clone)]
enum Phase {
    Idle,
    /// Bytes going to the server.
    Uploading {
        sent: f64,
        total: f64,
    },
    /// Upload finished; the server is reading the file.
    Reading,
    Cancelled,
    Preview(Report),
    Applying,
    Done {
        file: String,
        applied: Applied,
    },
    Failed(String),
}

fn format_label(format: &str) -> &'static str {
    match format {
        "native" => "srep archive",
        "apkg" => "Anki package",
        "csv" => "CSV file",
        "tsv" => "tab-separated file",
        _ => "file",
    }
}

fn import_error(status: i32, code: &str) -> String {
    let text = match code {
        "unknown_format" => "This file type is not recognised. Use an srep archive (.zip), an Anki package (.apkg), or a .csv, .tsv or .txt file.",
        "empty_file" => "The file is empty.",
        "deck_required" => "Choose a target deck, or pick “Use the deck column in the file” if the file has a deck column.",
        "deck_not_found" => "The target deck no longer exists. Pick another one.",
        "note_type_not_found" => "The Basic note type was not found, so the rows cannot be imported.",
        "no_field_columns" => "No column matched a field of the note type. The first row should name the columns (for example Front and Back), or untick “First row is a header”.",
        "unknown_column" => "A column in the file does not match a field of the note type.",
        "invalid_encoding" => "The file is not UTF-8 text. Save it as UTF-8 and try again.",
        "invalid_csv" | "invalid_archive" => "The file could not be read. It may be damaged or not what its extension says.",
        "invalid_collection" => "This Anki package could not be read. Export it again from Anki.",
        "unsupported_version" => "This file comes from a version of the format that srep cannot read.",
        "archive_entry_too_large" => "A file inside the archive is larger than the server allows.",
        "payload_too_large" => "The file is larger than the server accepts. The limit is SREP_IMPORT_MAX_BYTES (200 MB unless changed).",
        "unknown_or_expired_token" => "The preview expired or the server restarted. Preview the file again.",
        "unauthorized" => "You are signed out. Log in again, then retry.",
        _ => "",
    };
    if !text.is_empty() {
        return text.to_string();
    }
    match status {
        0 => "The server did not answer. Check your connection and try again.".to_string(),
        401 => "You are signed out. Log in again, then retry.".to_string(),
        413 => "The file is larger than the server accepts. The limit is SREP_IMPORT_MAX_BYTES (200 MB unless changed).".to_string(),
        _ => format!("The import failed (HTTP {status}). Nothing was added."),
    }
}

fn error_code_of(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
struct ImportSignals {
    picked: RwSignal<Option<PickedFile>>,
    phase: RwSignal<Phase>,
    deck: RwSignal<String>,
    header: RwSignal<bool>,
    history: RwSignal<bool>,
}

fn start_preview(s: ImportSignals) {
    let Some(file) = s.picked.get_untracked() else {
        return;
    };
    let kind = FileKind::of(&file.name);
    let mut params: Vec<String> = Vec::new();
    if let Some(format) = kind.format_param() {
        params.push(format!("format={format}"));
    }
    if kind.is_table() {
        let deck = s.deck.get_untracked();
        if deck.is_empty() {
            s.phase.set(Phase::Failed(import_error(0, "deck_required")));
            return;
        }
        if deck != COLUMN_CHOICE {
            params.push(format!("deckId={deck}"));
        }
        params.push(format!("header={}", s.header.get_untracked()));
    }
    if matches!(kind, FileKind::Anki | FileKind::Zip) && !s.history.get_untracked() {
        params.push("history=false".to_string());
    }
    let url = if params.is_empty() {
        "/api/import/dry-run".to_string()
    } else {
        format!("/api/import/dry-run?{}", params.join("&"))
    };
    s.phase.set(Phase::Uploading {
        sent: 0.0,
        total: file.size,
    });
    let phase = s.phase;
    spawn_local(async move {
        let csrf = match api::get_json::<CsrfReply>("/api/auth/status").await {
            Ok(reply) => reply.csrf_token,
            Err(error) => {
                phase.set(Phase::Failed(import_error(i32::from(error.status), "")));
                return;
            }
        };
        let uploaded = browser_io::upload(IMPORT_INPUT_ID, &url, &csrf, move |sent, total| {
            if total > 0.0 && sent >= total {
                phase.set(Phase::Reading);
            } else {
                phase.set(Phase::Uploading { sent, total });
            }
        })
        .await;
        if uploaded.status == -1 {
            phase.set(Phase::Cancelled);
            return;
        }
        if uploaded.status == 200 {
            match serde_json::from_str::<DryRunReply>(&uploaded.body) {
                Ok(reply) => phase.set(Phase::Preview(reply.report)),
                Err(_) => phase.set(Phase::Failed(
                    "The server sent a reply this page could not read. Nothing was added."
                        .to_string(),
                )),
            }
        } else {
            phase.set(Phase::Failed(import_error(
                uploaded.status,
                &error_code_of(&uploaded.body),
            )));
        }
    });
}

/// Drop the preview and tell the server to delete the upload it is holding.
/// The server also deletes it after 30 minutes, so a failure here is harmless.
fn discard_preview(phase: RwSignal<Phase>, token: String) {
    phase.set(Phase::Idle);
    spawn_local(async move {
        let _ = api::post_json_csrf::<serde_json::Value, _>(
            "/api/import/discard",
            &json!({ "importToken": token }),
        )
        .await;
    });
}

fn apply_import(s: ImportSignals, token: String) {
    let file = s.picked.get_untracked().map(|f| f.name).unwrap_or_default();
    s.phase.set(Phase::Applying);
    let phase = s.phase;
    let picked = s.picked;
    spawn_local(async move {
        let result = api::post_json_csrf::<Applied, _>(
            "/api/import/apply",
            &json!({ "importToken": token }),
        )
        .await;
        match result {
            Ok(applied) => {
                browser_io::clear_file(IMPORT_INPUT_ID);
                picked.set(None);
                phase.set(Phase::Done { file, applied });
            }
            Err(error) => phase.set(Phase::Failed(import_error(
                i32::from(error.status),
                &error.code().unwrap_or_default(),
            ))),
        }
    });
}

/// Value of the target-deck select meaning "read the deck from a column".
const COLUMN_CHOICE: &str = "column";

fn count_item(label: &'static str, value: u32) -> impl IntoView {
    view! {
        <div>
            <dt>{label}</dt>
            <dd>{value}</dd>
        </div>
    }
}

fn notes_list(items: Vec<(u32, String)>, class: &'static str) -> impl IntoView {
    (!items.is_empty()).then(|| {
        view! {
            <ul class=class>
                {items
                    .into_iter()
                    .map(|(count, message)| {
                        view! {
                            <li>
                                <span class="data-num">{count}</span>
                                <span>{message}</span>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
        }
    })
}

#[component]
fn ImportSection(decks: RwSignal<Vec<DeckOption>>, decks_failed: RwSignal<bool>) -> impl IntoView {
    let signals = ImportSignals {
        picked: RwSignal::new(None),
        phase: RwSignal::new(Phase::Idle),
        deck: RwSignal::new(String::new()),
        header: RwSignal::new(true),
        history: RwSignal::new(true),
    };
    let ImportSignals {
        picked,
        phase,
        deck,
        header,
        history,
    } = signals;

    let busy = move || {
        matches!(
            phase.get(),
            Phase::Uploading { .. } | Phase::Reading | Phase::Applying
        )
    };
    let kind = move || {
        picked
            .get()
            .map_or(FileKind::Other, |file| FileKind::of(&file.name))
    };
    let target_decks = move || {
        decks
            .get()
            .into_iter()
            .filter(|d| d.archived_at.is_none())
            .collect::<Vec<_>>()
    };

    let on_pick = move |_| {
        let file = browser_io::current_file(IMPORT_INPUT_ID);
        if let Some(file) = &file {
            // Plain-text exports have no header row; spreadsheets do.
            header.set(FileKind::of(&file.name) != FileKind::Text);
        }
        picked.set(file);
        phase.set(Phase::Idle);
    };

    view! {
        <h3>"Import"</h3>
        <p class="tui-dim">
            "Add cards from an srep archive, an Anki package or a spreadsheet. You see a preview of what would change first, and nothing is written until you confirm. Notes that are already in your library are skipped, so importing the same file twice is safe."
        </p>
        <label class="data-file">
            "Import file"
            <input
                id=IMPORT_INPUT_ID
                type="file"
                accept=".zip,.apkg,.colpkg,.csv,.tsv,.txt"
                disabled=busy
                on:change=on_pick
            />
        </label>
        <p class="tui-dim data-hint">
            "srep archive (.zip), Anki package (.apkg), or CSV / TSV / text (.csv, .tsv, .txt). Up to 200 MB unless the server sets SREP_IMPORT_MAX_BYTES."
        </p>

        {move || {
            picked.get().map(|file| {
                let size = file.size;
                view! {
                    <p class="data-picked">
                        <strong>{file.name}</strong>
                        <span class="tui-dim">{human_size(size)}</span>
                    </p>
                    {(size > LARGE_FILE_BYTES).then(|| view! {
                        <p class="tui-dim">
                            "This is a large file. The server spools it to disk while it previews and keeps it for up to 30 minutes so “Import now” does not upload it again, then deletes it. Keep this tab open until it finishes."
                        </p>
                    })}
                }
            })
        }}

        {move || {
            (picked.get().is_some() && kind().is_table()).then(|| view! {
                <div class="data-options">
                    <label>
                        "Add the rows to"
                        <select
                            aria-label="Target deck"
                            disabled=busy
                            prop:value=move || deck.get()
                            on:change=move |event| deck.set(event_target_value(&event))
                        >
                            <option value="" selected=move || deck.get().is_empty()>"Choose a deck…"</option>
                            <option value=COLUMN_CHOICE selected=move || deck.get() == COLUMN_CHOICE>
                                "Use the deck column in the file"
                            </option>
                            {move || deck_options(deck, target_decks())}
                        </select>
                    </label>
                    {move || {
                        decks_failed
                            .get()
                            .then(|| view! { <p class="tui-dim">"Could not load your decks."</p> })
                    }}
                    <label class="data-check">
                        <input
                            type="checkbox"
                            disabled=busy
                            prop:checked=move || header.get()
                            on:change=move |event| header.set(event_target_checked(&event))
                        />
                        "First row is a header"
                    </label>
                    <p class="tui-dim">
                        "Each row becomes a Basic note. With a header, columns are matched by name (Front, Back, tags, deck); without one, the first column is the front and the second the back."
                    </p>
                </div>
            })
        }}

        {move || {
            matches!(kind(), FileKind::Anki | FileKind::Zip)
                .then(|| picked.get().is_some())
                .filter(|show| *show)
                .map(|_| view! {
                    <div class="data-options">
                        <label class="data-check">
                            <input
                                type="checkbox"
                                disabled=busy
                                prop:checked=move || history.get()
                                on:change=move |event| history.set(event_target_checked(&event))
                            />
                            "Import review history (Anki packages)"
                        </label>
                    </div>
                })
        }}

        {move || {
            match phase.get() {
                Phase::Idle | Phase::Cancelled | Phase::Failed(_) => {
                    let message = match phase.get() {
                        Phase::Failed(text) => view! { <p class="error" role="alert">{text}</p> }.into_any(),
                        Phase::Cancelled => view! { <p class="tui-dim" role="status">"Cancelled. Nothing was added."</p> }.into_any(),
                        _ => ().into_any(),
                    };
                    view! {
                        <div class="data-actions">
                            <button
                                type="button"
                                class="browse-btn"
                                disabled=move || picked.get().is_none()
                                on:click=move |_| start_preview(signals)
                            >
                                "Preview import"
                            </button>
                        </div>
                        {message}
                    }
                    .into_any()
                }
                Phase::Uploading { sent, total } => {
                    let percent = if total > 0.0 { (sent / total * 100.0).floor() as u32 } else { 0 };
                    view! {
                        <div class="data-progress" role="status">
                            <progress aria-label="Upload progress" max=total.max(1.0) value=sent></progress>
                            <span class="tui-dim">
                                {format!("Uploading {} of {} ({percent}%)", human_size(sent), human_size(total))}
                            </span>
                        </div>
                        <div class="data-actions">
                            <button type="button" class="browse-btn" on:click=move |_| browser_io::abort_upload()>
                                "Cancel upload"
                            </button>
                        </div>
                    }
                    .into_any()
                }
                Phase::Reading => view! {
                    <p class="tui-dim" role="status" aria-busy="true">
                        "Upload finished. The server is reading the file and checking it against your library. Nothing has been added yet."
                    </p>
                    <div class="data-actions">
                        <button type="button" class="browse-btn" on:click=move |_| browser_io::abort_upload()>
                            "Cancel preview"
                        </button>
                    </div>
                }
                .into_any(),
                Phase::Applying => view! {
                    <p class="tui-dim" role="status" aria-busy="true">
                        "Importing. Large files can take a while, keep this tab open."
                    </p>
                }
                .into_any(),
                Phase::Preview(report) => {
                    let counts = report.would_import.clone();
                    let nothing = counts.total() == 0;
                    let token = report.import_token.clone();
                    let discard_token = report.import_token.clone();
                    let conflicts = report.conflicts.iter().map(|c| (c.count, c.message.clone())).collect();
                    let warnings = report.warnings.iter().map(|w| (w.count, w.message.clone())).collect();
                    view! {
                        <div class="data-report" role="region" aria-label="Import preview">
                            <p class="data-report-title">
                                {if nothing {
                                    format!("Nothing new in this {}.", format_label(&report.format))
                                } else {
                                    format!("This {} would add:", format_label(&report.format))
                                }}
                            </p>
                            <dl class="data-counts">
                                {count_item("Decks", counts.decks)}
                                {count_item("Notes", counts.notes)}
                                {count_item("Cards", counts.cards)}
                                {(counts.reviews > 0).then(|| count_item("Reviews", counts.reviews))}
                                {(counts.media > 0).then(|| count_item("Media files", counts.media))}
                                {(counts.note_types > 0).then(|| count_item("Note types", counts.note_types))}
                                {(counts.presets > 0).then(|| count_item("Presets", counts.presets))}
                            </dl>
                            {nothing.then(|| view! {
                                <p class="tui-dim">"Everything in this file is already in your library."</p>
                            })}
                            {notes_list(conflicts, "data-notes")}
                            {notes_list(warnings, "data-notes data-warnings")}
                        </div>
                        <div class="data-actions">
                            <button
                                type="button"
                                class="data-primary"
                                disabled=nothing
                                on:click=move |_| apply_import(signals, token.clone())
                            >
                                "Import now"
                            </button>
                            <button type="button" class="browse-btn" on:click=move |_| discard_preview(phase, discard_token.clone())>
                                "Discard preview"
                            </button>
                        </div>
                    }
                    .into_any()
                }
                Phase::Done { file, applied } => {
                    let imported = applied.imported.clone();
                    let sk = applied.skipped.clone();
                    let skipped: Vec<(u32, String)> = [
                        (sk.notes, "notes already in your library were skipped"),
                        (sk.cards, "cards already in your library were skipped"),
                        (sk.reviews, "review entries were skipped"),
                        (sk.media, "media files were skipped"),
                    ]
                    .into_iter()
                    .filter(|(n, _)| *n > 0)
                    .map(|(n, text)| (n, text.to_string()))
                    .collect();
                    let warnings = applied.warnings.iter().map(|w| (w.count, w.message.clone())).collect();
                    view! {
                        <div class="data-report" role="status" aria-label="Import result">
                            <p class="data-report-title">{format!("Imported {file}.")}</p>
                            <dl class="data-counts">
                                {count_item("Decks added", imported.decks)}
                                {count_item("Notes added", imported.notes)}
                                {count_item("Cards added", imported.cards)}
                                {(imported.reviews > 0).then(|| count_item("Reviews added", imported.reviews))}
                                {(imported.media > 0).then(|| count_item("Media added", imported.media))}
                            </dl>
                            {notes_list(skipped, "data-notes")}
                            {notes_list(warnings, "data-notes data-warnings")}
                        </div>
                        <div class="data-actions">
                            <button type="button" class="browse-btn" on:click=move |_| phase.set(Phase::Idle)>
                                "Import another file"
                            </button>
                        </div>
                    }
                    .into_any()
                }
            }
        }}
    }
}

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

#[component]
fn CommandLine(label: &'static str, command: &'static str) -> impl IntoView {
    let copied = RwSignal::new(false);
    let copy = move |_| {
        spawn_local(async move {
            if browser_io::copy_to_clipboard(command).await {
                copied.set(true);
                reset_after_delay(copied);
            }
        });
    };
    view! {
        <div class="data-command">
            <span class="tui-dim">{label}</span>
            <div class="data-command-line">
                <code>{command}</code>
                <button type="button" class="browse-btn" aria-label=format!("Copy command: {command}") on:click=copy>
                    {move || if copied.get() { "Copied" } else { "Copy" }}
                </button>
            </div>
        </div>
    }
}

/// Flip `flag` back to false after a couple of seconds.
fn reset_after_delay(flag: RwSignal<bool>) {
    spawn_local(async move {
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Some(window) = web_sys::window() {
                let _ =
                    window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 2000);
            }
        });
        let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
        flag.set(false);
    });
}

#[component]
fn BackupSection() -> impl IntoView {
    view! {
        <h3>"Backup and restore"</h3>
        <p class="tui-dim">
            "A full backup is a command-line job, not a button: it covers the whole database (settings and sign-in credentials too) and every media file, which the archive above does not. Run these on the machine that hosts srep."
        </p>
        <CommandLine label="Back up (safe while the server runs)" command="srep backup --out backup.zip" />
        <CommandLine label="Restore (stop the server first)" command="srep restore --from backup.zip --yes" />
        <p class="tui-dim">
            "These commands work with the default SQLite database. With Postgres they stop with an error: use "
            <code>"pg_dump"</code>
            " and "
            <code>"pg_restore"</code>
            ", and copy the media directory yourself."
        </p>
    }
}
