//! Anki `.apkg` importer.
//!
//! Supports the legacy collection formats (`collection.anki2` / `.anki21`,
//! JSON models and decks) and, best effort, the newer zstd-compressed package
//! (`collection.anki21b`, schema 18 with protobuf notetype configs).
//!
//! Anki scheduling is converted to srep's FSRS state: cards that have review
//! history are replayed through FSRS (so the cached state matches
//! `/api/study/verify`); cards without history get a heuristic state derived
//! from interval and ease.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use regex::{Captures, Regex};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Row;
use srep_domain::builtin::{builtin_preset, DEFAULT_PRESET_ID};
use srep_domain::core::card_plan::field_checksum;
use srep_domain::core::ids::new_id;
use srep_domain::types::{
    CardRow, DeckRow, MediaRow, NoteRow, NoteTypeWithTemplates, PresetRow, TemplateRow,
};
use srep_study::fsrs_adapter::{
    build_fsrs, new_card_fields, schedule_fsrs_card, to_fsrs_card, SchedulerPreset,
};
use srep_study::types::SchedFields;
use zip::ZipArchive;

use crate::collection::{Collection, MediaSource, NoteEntry, ReviewEntry};
use crate::native::{read_limited, Zip};

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone)]
pub struct Warning {
    pub code: &'static str,
    pub message: String,
    pub count: u32,
}

impl Warning {
    fn new(code: &'static str, message: impl Into<String>, count: u32) -> Self {
        Self {
            code,
            message: message.into(),
            count,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Max decompressed size of non-media zip entries.
    pub entry: u64,
    /// Max size of one media file.
    pub media: u64,
}

pub struct ApkgMedia {
    archive: Zip,
    /// sha256 -> (zip entry name, zstd-compressed)
    index: HashMap<String, (String, bool)>,
    limit: u64,
}

impl MediaSource for ApkgMedia {
    fn load(&mut self, row: &MediaRow) -> Result<Vec<u8>> {
        let (name, zstd) = self
            .index
            .get(&row.sha256)
            .ok_or_else(|| anyhow!("unknown media"))?
            .clone();
        let entry = self.archive.by_name(&name)?;
        read_maybe_zstd(entry, zstd, self.limit)
    }
}

pub struct Parsed {
    pub collection: Collection,
    pub media: ApkgMedia,
    pub warnings: Vec<Warning>,
    pub schema: &'static str,
}

/// Stream a (possibly zstd-compressed) zip entry into `out`, failing with
/// `archive_entry_too_large` past `limit` decompressed bytes. Used for the
/// collection database, which can be far larger than one media file, so it
/// goes to disk instead of into memory.
fn copy_maybe_zstd<R: Read, W: Write>(r: R, zstd: bool, limit: u64, out: &mut W) -> Result<u64> {
    let copy = |r: &mut dyn Read, out: &mut W| -> Result<u64> {
        let n = std::io::copy(&mut r.take(limit.saturating_add(1)), out)?;
        if n > limit {
            bail!("archive_entry_too_large");
        }
        Ok(n)
    };
    if zstd {
        let mut dec =
            ruzstd::decoding::StreamingDecoder::new(r).map_err(|e| anyhow!("zstd error: {e}"))?;
        copy(&mut dec, out)
    } else {
        let mut r = r;
        copy(&mut r, out)
    }
}

fn read_maybe_zstd<R: Read>(r: R, zstd: bool, limit: u64) -> Result<Vec<u8>> {
    if zstd {
        let dec =
            ruzstd::decoding::StreamingDecoder::new(r).map_err(|e| anyhow!("zstd error: {e}"))?;
        read_limited(dec, limit)
    } else {
        read_limited(r, limit)
    }
}

// --- minimal protobuf reader ---------------------------------------------------

enum PbVal<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut shift = 0;
    let mut out = 0u64;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(out);
        }
        shift += 7;
    }
    None
}

fn pb_fields(buf: &[u8]) -> Vec<(u32, PbVal<'_>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let Some(tag) = pb_varint(buf, &mut pos) else {
            break;
        };
        let field = (tag >> 3) as u32;
        match tag & 7 {
            0 => {
                let Some(v) = pb_varint(buf, &mut pos) else {
                    break;
                };
                out.push((field, PbVal::Varint(v)));
            }
            1 => pos += 8,
            5 => pos += 4,
            2 => {
                let Some(len) = pb_varint(buf, &mut pos) else {
                    break;
                };
                let end = pos.saturating_add(len as usize);
                if end > buf.len() {
                    break;
                }
                out.push((field, PbVal::Bytes(&buf[pos..end])));
                pos = end;
            }
            _ => break,
        }
    }
    out
}

fn pb_str(buf: &[u8], field: u32) -> Option<String> {
    pb_fields(buf).into_iter().find_map(|(f, v)| match v {
        PbVal::Bytes(b) if f == field => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    })
}

fn pb_u64(buf: &[u8], field: u32) -> Option<u64> {
    pb_fields(buf).into_iter().find_map(|(f, v)| match v {
        PbVal::Varint(n) if f == field => Some(n),
        _ => None,
    })
}

// --- Anki rows ---------------------------------------------------------------------

struct AnkiModel {
    id: i64,
    name: String,
    cloze: bool,
    fields: Vec<String>,
    sort_idx: i32,
    templates: Vec<(String, String, String)>, // name, qfmt, afmt
    has_css: bool,
}

struct AnkiDeck {
    id: i64,
    name: String,
    dyn_deck: bool,
    conf: i64,
}

struct AnkiNote {
    id: i64,
    guid: String,
    mid: i64,
    modified: i64,
    tags: String,
    flds: String,
}

struct AnkiCard {
    id: i64,
    nid: i64,
    did: i64,
    ord: i64,
    ctype: i64,
    queue: i64,
    due: i64,
    ivl: i64,
    factor: i64,
    reps: i64,
    lapses: i64,
    left: i64,
    odue: i64,
    odid: i64,
    flags: i64,
}

struct AnkiRev {
    id: i64,
    cid: i64,
    ease: i64,
    time: i64,
}

/// Anki's stock note type stylesheet; anything else counts as custom styling.
fn is_custom_css(css: &str) -> bool {
    const STOCK: &str = ".card{font-family:arial;font-size:20px;text-align:center;color:black;background-color:white;}";
    let norm: String = css.chars().filter(|c| !c.is_whitespace()).collect();
    !norm.is_empty() && norm != STOCK
}

fn clamp_i32(v: i64, lo: i32, hi: i32) -> i32 {
    v.clamp(i64::from(lo), i64::from(hi)) as i32
}

fn steps_from(value: Option<&Value>, default: &[i32]) -> Vec<i32> {
    let Some(arr) = value.and_then(Value::as_array) else {
        return default.to_vec();
    };
    let steps: Vec<i32> = arr
        .iter()
        .filter_map(Value::as_f64)
        .map(|m| (m.round() as i64).clamp(1, 43_200) as i32)
        .take(10)
        .collect();
    steps
}

fn sanitize_segment(seg: &str) -> String {
    let cleaned: String = seg
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace(':', "-");
    let cleaned: String = cleaned.trim().chars().take(100).collect();
    if cleaned.is_empty() {
        "Unnamed".to_string()
    } else {
        cleaned
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(v) = hex {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Read an `.apkg` from the spooled upload at `file`. Scratch space for the
/// unpacked collection database goes under `tmp_dir`.
pub async fn parse(file: File, limits: Limits, tmp_dir: &Path, now_ms: i64) -> Result<Parsed> {
    let mut archive = ZipArchive::new(BufReader::new(file)).context("not a zip archive")?;
    let mut warnings: Vec<Warning> = Vec::new();

    // Package version: protobuf `meta` {1: version}. 3 = latest (zstd).
    let meta_version = match archive.by_name("meta") {
        Ok(entry) => read_limited(entry, 4096)
            .ok()
            .and_then(|b| pb_u64(&b, 1))
            .unwrap_or(0),
        Err(_) => 0,
    };
    let latest = meta_version >= 3;

    let (entry_name, zstd_db, schema) = if archive.by_name("collection.anki21b").is_ok() {
        ("collection.anki21b", true, "anki21b")
    } else if archive.by_name("collection.anki21").is_ok() {
        ("collection.anki21", false, "anki21")
    } else if archive.by_name("collection.anki2").is_ok() {
        ("collection.anki2", false, "anki2")
    } else {
        bail!("unknown_format");
    };
    std::fs::create_dir_all(tmp_dir)?;
    let dir = tempfile::Builder::new()
        .prefix("anki-")
        .tempdir_in(tmp_dir)?;
    let db_path = dir.path().join("collection.sqlite");
    crate::blocking(|| -> Result<()> {
        let entry = archive.by_name(entry_name)?;
        let mut out = BufWriter::new(File::create(&db_path)?);
        copy_maybe_zstd(entry, zstd_db, limits.entry, &mut out).context("reading collection")?;
        out.flush()?;
        Ok(())
    })?;
    let mut header = [0u8; 15];
    let has_header = File::open(&db_path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok();
    if !has_header || &header != b"SQLite format 3" {
        bail!("invalid_collection");
    }

    // ---- read the Anki sqlite -----------------------------------------------------
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .context("open collection")?;

    let has_table = |name: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name = ?",
            )
            .bind(name)
            .fetch_one(&pool)
            .await
            .map(|n| n > 0)
            .unwrap_or(false)
        }
    };
    if !has_table("notes").await || !has_table("cards").await || !has_table("col").await {
        bail!("invalid_collection");
    }
    let modern_schema = has_table("notetypes").await;

    let col_row = sqlx::query("SELECT crt, models, decks, dconf FROM col LIMIT 1")
        .fetch_one(&pool)
        .await
        .context("reading col")?;
    let crt: i64 = col_row.try_get("crt")?;

    let mut models: Vec<AnkiModel> = Vec::new();
    let mut decks: Vec<AnkiDeck> = Vec::new();
    let mut dconf: Vec<(i64, Value)> = Vec::new();

    let models_json: String = col_row.try_get("models").unwrap_or_default();
    if !models_json.trim().is_empty() && models_json.trim() != "{}" {
        let v: Value = serde_json::from_str(&models_json).context("models json")?;
        if let Some(map) = v.as_object() {
            for (_, m) in map {
                let mut fields: Vec<(i64, String)> = m["flds"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|f| {
                                (
                                    f["ord"].as_i64().unwrap_or(0),
                                    f["name"].as_str().unwrap_or("Field").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                fields.sort_by_key(|f| f.0);
                let mut tmpls: Vec<(i64, String, String, String)> = m["tmpls"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|t| {
                                (
                                    t["ord"].as_i64().unwrap_or(0),
                                    t["name"].as_str().unwrap_or("Card").to_string(),
                                    t["qfmt"].as_str().unwrap_or("").to_string(),
                                    t["afmt"].as_str().unwrap_or("").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                tmpls.sort_by_key(|t| t.0);
                models.push(AnkiModel {
                    id: m["id"].as_i64().unwrap_or(0),
                    name: m["name"].as_str().unwrap_or("Imported").to_string(),
                    cloze: m["type"].as_i64() == Some(1),
                    fields: fields.into_iter().map(|f| f.1).collect(),
                    sort_idx: m["sortf"].as_i64().unwrap_or(0) as i32,
                    templates: tmpls.into_iter().map(|t| (t.1, t.2, t.3)).collect(),
                    has_css: m["css"].as_str().is_some_and(is_custom_css),
                });
            }
        }
        let decks_json: String = col_row.try_get("decks").unwrap_or_default();
        if let Ok(v) = serde_json::from_str::<Value>(&decks_json) {
            if let Some(map) = v.as_object() {
                for (_, d) in map {
                    decks.push(AnkiDeck {
                        id: d["id"].as_i64().unwrap_or(0),
                        name: d["name"].as_str().unwrap_or("Imported").to_string(),
                        dyn_deck: d["dyn"].as_i64() == Some(1),
                        conf: d["conf"].as_i64().unwrap_or(1),
                    });
                }
            }
        }
        let dconf_json: String = col_row.try_get("dconf").unwrap_or_default();
        if let Ok(v) = serde_json::from_str::<Value>(&dconf_json) {
            if let Some(map) = v.as_object() {
                for (_, c) in map {
                    dconf.push((c["id"].as_i64().unwrap_or(0), c.clone()));
                }
            }
        }
    }
    if models.is_empty() && modern_schema {
        // Schema 18: notetypes / fields / templates / decks tables.
        let nt_rows = sqlx::query("SELECT id, name, config FROM notetypes")
            .fetch_all(&pool)
            .await?;
        for r in nt_rows {
            let id: i64 = r.try_get("id")?;
            let config: Vec<u8> = r.try_get("config").unwrap_or_default();
            let fields: Vec<String> =
                sqlx::query("SELECT name FROM fields WHERE ntid = ? ORDER BY ord")
                    .bind(id)
                    .fetch_all(&pool)
                    .await?
                    .iter()
                    .map(|f| f.try_get::<String, _>("name").unwrap_or_default())
                    .collect();
            let templates: Vec<(String, String, String)> =
                sqlx::query("SELECT name, config FROM templates WHERE ntid = ? ORDER BY ord")
                    .bind(id)
                    .fetch_all(&pool)
                    .await?
                    .iter()
                    .map(|t| {
                        let cfg: Vec<u8> = t.try_get("config").unwrap_or_default();
                        (
                            t.try_get::<String, _>("name").unwrap_or_default(),
                            pb_str(&cfg, 1).unwrap_or_default(),
                            pb_str(&cfg, 2).unwrap_or_default(),
                        )
                    })
                    .collect();
            models.push(AnkiModel {
                id,
                name: r.try_get("name")?,
                cloze: pb_u64(&config, 1) == Some(1),
                fields,
                sort_idx: pb_u64(&config, 2).unwrap_or(0) as i32,
                templates,
                has_css: pb_str(&config, 3).is_some_and(|c| is_custom_css(&c)),
            });
        }
        let deck_rows = sqlx::query("SELECT id, name FROM decks")
            .fetch_all(&pool)
            .await?;
        for r in deck_rows {
            let name: String = r.try_get("name")?;
            decks.push(AnkiDeck {
                id: r.try_get("id")?,
                name: name.replace('\u{1f}', "::"),
                dyn_deck: false,
                conf: 1,
            });
        }
        warnings.push(Warning::new(
            "deck_options_not_imported",
            "Deck options from the newer Anki format are not imported; the default preset is used.",
            1,
        ));
    }
    if models.is_empty() {
        bail!("invalid_collection");
    }
    let _ = latest;

    let note_rows = sqlx::query("SELECT id, guid, mid, mod, tags, flds FROM notes ORDER BY id")
        .fetch_all(&pool)
        .await?;
    let mut anki_notes: Vec<AnkiNote> = Vec::with_capacity(note_rows.len());
    for r in &note_rows {
        anki_notes.push(AnkiNote {
            id: r.try_get("id")?,
            guid: r.try_get("guid")?,
            mid: r.try_get("mid")?,
            modified: r.try_get("mod")?,
            tags: r.try_get("tags").unwrap_or_default(),
            flds: r.try_get("flds").unwrap_or_default(),
        });
    }
    drop(note_rows);
    let card_rows = sqlx::query(
        "SELECT id, nid, did, ord, type, queue, due, ivl, factor, reps, lapses, left, odue, odid, flags \
         FROM cards ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    let mut anki_cards: Vec<AnkiCard> = Vec::with_capacity(card_rows.len());
    for r in &card_rows {
        anki_cards.push(AnkiCard {
            id: r.try_get("id")?,
            nid: r.try_get("nid")?,
            did: r.try_get("did")?,
            ord: r.try_get("ord")?,
            ctype: r.try_get("type")?,
            queue: r.try_get("queue")?,
            due: r.try_get("due")?,
            ivl: r.try_get("ivl")?,
            factor: r.try_get("factor")?,
            reps: r.try_get("reps")?,
            lapses: r.try_get("lapses")?,
            left: r.try_get("left")?,
            odue: r.try_get("odue")?,
            odid: r.try_get("odid")?,
            flags: r.try_get("flags")?,
        });
    }
    drop(card_rows);
    let rev_rows = sqlx::query("SELECT id, cid, ease, time, type FROM revlog ORDER BY id")
        .fetch_all(&pool)
        .await?;
    let mut anki_revs: Vec<AnkiRev> = Vec::with_capacity(rev_rows.len());
    let mut skipped_revs = 0u32;
    for r in &rev_rows {
        let ease: i64 = r.try_get("ease")?;
        let kind: i64 = r.try_get("type")?;
        if !(1..=4).contains(&ease) || kind > 2 {
            skipped_revs += 1;
            continue;
        }
        anki_revs.push(AnkiRev {
            id: r.try_get("id")?,
            cid: r.try_get("cid")?,
            ease,
            time: r.try_get("time")?,
        });
    }
    drop(rev_rows);
    pool.close().await;
    drop(dir);
    if skipped_revs > 0 {
        warnings.push(Warning::new(
            "reviews_skipped",
            "Manual, rescheduled and filtered-deck (cram) review entries are not imported.",
            skipped_revs,
        ));
    }

    // ---- media index ------------------------------------------------------------------
    let mut names: HashMap<String, String> = HashMap::new(); // anki filename -> zip entry
    let mut media_zstd = false;
    if let Ok(entry) = archive.by_name("media") {
        let raw = read_limited(entry, limits.entry)?;
        let text = if latest {
            media_zstd = true;
            read_maybe_zstd(Cursor::new(raw), true, limits.entry).unwrap_or_default()
        } else {
            raw
        };
        if latest {
            // MediaEntries { repeated MediaEntry entries = 1 { name = 1 } }
            let mut idx = 0u32;
            for (f, v) in pb_fields(&text) {
                if let (1, PbVal::Bytes(b)) = (f, v) {
                    if let Some(name) = pb_str(b, 1) {
                        names.insert(name, idx.to_string());
                    }
                    idx += 1;
                }
            }
        } else if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&text) {
            for (entry_name, v) in map {
                if let Some(n) = v.as_str() {
                    names.insert(n.to_string(), entry_name);
                }
            }
        }
    }

    // ---- build the collection ----------------------------------------------------------
    let default_preset = builtin_preset();
    let mut presets: Vec<PresetRow> = Vec::new();
    let mut conf_to_preset: HashMap<i64, usize> = HashMap::new();
    for (id, c) in &dconf {
        let name = c["name"].as_str().unwrap_or("Imported").trim().to_string();
        let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
        let name = if name.is_empty() {
            "Imported".into()
        } else {
            name
        };
        let preset = PresetRow {
            id: new_id(),
            name,
            new_per_day: clamp_i32(c["new"]["perDay"].as_i64().unwrap_or(20), 0, 9999),
            reviews_per_day: clamp_i32(c["rev"]["perDay"].as_i64().unwrap_or(200), 0, 9999),
            desired_retention: 0.9,
            learning_steps: steps_from(c["new"].get("delays"), &default_preset.learning_steps),
            relearning_steps: steps_from(
                c["lapse"].get("delays"),
                &default_preset.relearning_steps,
            ),
            max_interval: clamp_i32(c["rev"]["maxIvl"].as_i64().unwrap_or(36_500), 1, 36_500),
            fsrs_params: None,
            bury_siblings: c["new"]["bury"].as_bool().unwrap_or(false)
                || c["rev"]["bury"].as_bool().unwrap_or(false),
            new_order: if c["new"]["order"].as_i64() == Some(0) {
                "random".into()
            } else {
                "added".into()
            },
        };
        conf_to_preset.insert(*id, presets.len());
        presets.push(preset);
    }

    // Note types.
    let mut note_types: Vec<NoteTypeWithTemplates> = Vec::new();
    let mut model_index: HashMap<i64, usize> = HashMap::new();
    let mut script_removed = 0u32;
    let mut unsupported_tpl: HashSet<&'static str> = HashSet::new();
    let mut css_dropped = 0u32;
    let script_re = Regex::new(r"(?is)<script\b.*?</script\s*>").expect("script re");
    for m in &models {
        let nt_id = new_id();
        let strip = |s: &str, removed: &mut u32| -> String {
            let re = &script_re;
            if re.is_match(s) {
                *removed += 1;
            }
            re.replace_all(s, "").into_owned()
        };
        let mut templates: Vec<TemplateRow> = Vec::new();
        for (i, (name, q, a)) in m.templates.iter().enumerate() {
            let q = strip(q, &mut script_removed);
            let a = strip(a, &mut script_removed);
            for (needle, code) in [
                ("{{type:", "type-in answer"),
                ("{{tts ", "text-to-speech"),
                ("{{hint:", "hint fields"),
            ] {
                if q.contains(needle) || a.contains(needle) {
                    unsupported_tpl.insert(code);
                }
            }
            let a = a.replace("{{FrontSide}}", &q);
            templates.push(TemplateRow {
                id: new_id(),
                note_type_id: nt_id.clone(),
                name: name.clone(),
                ordinal: i as i32,
                front_tpl: q,
                back_tpl: a,
            });
        }
        if templates.is_empty() {
            let first = m.fields.first().cloned().unwrap_or_else(|| "Front".into());
            templates.push(TemplateRow {
                id: new_id(),
                note_type_id: nt_id.clone(),
                name: "Card 1".into(),
                ordinal: 0,
                front_tpl: if m.cloze {
                    format!("{{{{cloze:{first}}}}}")
                } else {
                    format!("{{{{{first}}}}}")
                },
                back_tpl: format!("{{{{{first}}}}}"),
            });
        }
        if m.has_css {
            css_dropped += 1;
        }
        model_index.insert(m.id, note_types.len());
        let sort = if (m.sort_idx as usize) < m.fields.len() {
            m.sort_idx
        } else {
            0
        };
        note_types.push(NoteTypeWithTemplates {
            id: nt_id,
            name: m.name.clone(),
            fields: m.fields.clone(),
            css_class: if m.cloze {
                "cloze".into()
            } else {
                "basic".into()
            },
            sort_field_idx: sort,
            templates,
        });
    }
    if script_removed > 0 {
        warnings.push(Warning::new(
            "javascript_removed",
            "JavaScript in card templates was removed.",
            script_removed,
        ));
    }
    if css_dropped > 0 {
        warnings.push(Warning::new(
            "custom_css_dropped",
            "Custom note type CSS is not imported; srep themes control card styling.",
            css_dropped,
        ));
    }
    for code in unsupported_tpl {
        warnings.push(Warning::new(
            "template_feature_unsupported",
            format!(
                "Template feature not supported by srep ({code}); the tag is left as plain text."
            ),
            1,
        ));
    }

    // Cards by note (to know which decks are used) and deck set.
    let deck_by_id: HashMap<i64, &AnkiDeck> = decks.iter().map(|d| (d.id, d)).collect();
    let mut used_decks: HashSet<i64> = HashSet::new();
    let note_ids: HashSet<i64> = anki_notes.iter().map(|n| n.id).collect();
    let card_deck = |c: &AnkiCard| if c.odid != 0 { c.odid } else { c.did };
    for c in &anki_cards {
        if note_ids.contains(&c.nid) {
            used_decks.insert(card_deck(c));
        }
    }
    // Deck rows with all ancestors (paths).
    let mut deck_rows: HashMap<String, DeckRow> = HashMap::new();
    let mut path_for_anki: HashMap<i64, String> = HashMap::new();
    let mut deck_conf_for_path: HashMap<String, i64> = HashMap::new();
    let mut fallback_deck_used = false;
    for did in &used_decks {
        let (raw_name, conf) = match deck_by_id.get(did) {
            Some(d) if !d.dyn_deck => (d.name.clone(), d.conf),
            _ => {
                fallback_deck_used = true;
                ("Imported".to_string(), 1)
            }
        };
        let segs: Vec<String> = raw_name.split("::").map(sanitize_segment).collect();
        let mut acc = String::new();
        let mut parent: Option<String> = None;
        for seg in &segs {
            if !acc.is_empty() {
                acc.push_str("::");
            }
            acc.push_str(seg);
            let id = if let Some(d) = deck_rows.get(&acc) {
                d.id.clone()
            } else {
                let id = new_id();
                deck_rows.insert(
                    acc.clone(),
                    DeckRow {
                        id: id.clone(),
                        parent_id: parent.clone(),
                        name: seg.clone(),
                        path: acc.clone(),
                        preset_id: DEFAULT_PRESET_ID.to_string(),
                        description: String::new(),
                        archived_at: None,
                    },
                );
                id
            };
            parent = Some(id);
        }
        deck_conf_for_path.insert(acc.clone(), conf);
        path_for_anki.insert(*did, acc);
    }
    if fallback_deck_used {
        warnings.push(Warning::new(
            "filtered_deck_cards",
            "Cards from filtered decks or unknown decks were placed in their home deck or an \"Imported\" deck.",
            1,
        ));
    }
    // Attach presets to leaf decks that carry a conf id.
    let mut used_presets: HashSet<usize> = HashSet::new();
    for (path, conf) in &deck_conf_for_path {
        if let (Some(idx), Some(d)) = (conf_to_preset.get(conf), deck_rows.get_mut(path)) {
            d.preset_id = presets[*idx].id.clone();
            used_presets.insert(*idx);
        }
    }
    let presets: Vec<PresetRow> = presets
        .into_iter()
        .enumerate()
        .filter(|(i, _)| used_presets.contains(i))
        .map(|(_, p)| p)
        .collect();

    // Media: hash every referenced file once.
    let mut media_rows: Vec<MediaRow> = Vec::new();
    let mut media_index: HashMap<String, (String, bool)> = HashMap::new();
    let mut name_to_sha: HashMap<String, String> = HashMap::new();
    let mut skipped_media = 0u32;
    crate::blocking(|| {
        let mut sorted: Vec<(&String, &String)> = names.iter().collect();
        sorted.sort();
        for (fname, entry_name) in sorted {
            let Ok(entry) = archive.by_name(entry_name) else {
                skipped_media += 1;
                continue;
            };
            let Ok(bytes) = read_maybe_zstd(entry, media_zstd, limits.media) else {
                skipped_media += 1;
                continue;
            };
            let Some(mime) = crate::mime::sniff(&bytes) else {
                skipped_media += 1;
                continue;
            };
            if mime == "image/svg+xml" {
                skipped_media += 1;
                continue;
            }
            let sha = hex::encode(Sha256::digest(&bytes));
            name_to_sha.insert(fname.clone(), sha.clone());
            if !media_index.contains_key(&sha) {
                media_index.insert(sha.clone(), (entry_name.clone(), media_zstd));
                media_rows.push(MediaRow {
                    id: new_id(),
                    sha256: sha,
                    mime: mime.to_string(),
                    size: bytes.len() as i64,
                    original_name: crate::anki_read::basename(fname),
                });
            }
        }
    });
    if skipped_media > 0 {
        warnings.push(Warning::new(
            "media_skipped",
            "Media files that are too large or of an unsupported type (including SVG/HTML) were skipped.",
            skipped_media,
        ));
    }

    // Notes.
    let img_re = Regex::new(r#"(?i)(<img\b[^>]*?\bsrc\s*=\s*)(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
        .expect("img re");
    let snd_re = Regex::new(r"\[sound:([^\]]+)\]").expect("sound re");
    let rewrite = |text: &str| -> String {
        let t = img_re.replace_all(text, |c: &Captures| {
            let val = c
                .get(2)
                .or_else(|| c.get(3))
                .or_else(|| c.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            match lookup(&name_to_sha, val) {
                Some(sha) => format!("{}\"{{{{media:{sha}}}}}\"", &c[1]),
                None => c[0].to_string(),
            }
        });
        snd_re
            .replace_all(&t, |c: &Captures| match lookup(&name_to_sha, &c[1]) {
                Some(sha) => format!("[sound:{{{{media:{sha}}}}}]"),
                None => c[0].to_string(),
            })
            .into_owned()
    };

    let mut notes: Vec<NoteEntry> = Vec::new();
    let mut note_map: HashMap<i64, (String, i64)> = HashMap::new(); // anki nid -> (srep id, model id)
    let mut missing_model = 0u32;
    for n in &anki_notes {
        let Some(&mi) = model_index.get(&n.mid) else {
            missing_model += 1;
            continue;
        };
        let nt = &note_types[mi];
        let mut fields: Vec<String> = n.flds.split('\u{1f}').map(rewrite).collect();
        fields.resize(nt.fields.len(), String::new());
        let id = new_id();
        let checksum = field_checksum(
            fields
                .get(nt.sort_field_idx as usize)
                .map(String::as_str)
                .unwrap_or(""),
        );
        let mut tags: Vec<String> = n
            .tags
            .split_whitespace()
            .map(|t| {
                t.chars()
                    .filter(|c| !c.is_control())
                    .take(100)
                    .collect::<String>()
            })
            .filter(|t| !t.is_empty())
            .collect();
        tags.sort();
        tags.dedup();
        note_map.insert(n.id, (id.clone(), n.mid));
        notes.push(NoteEntry {
            note: NoteRow {
                id,
                note_type_id: nt.id.clone(),
                guid: if n.guid.is_empty() {
                    new_id()
                } else {
                    n.guid.clone()
                },
                fields,
                created_at: n.id,
                updated_at: n.modified.saturating_mul(1000),
                checksum,
                deleted_at: None,
            },
            tags,
        });
    }
    if missing_model > 0 {
        warnings.push(Warning::new(
            "notes_skipped",
            "Notes whose note type is missing from the collection were skipped.",
            missing_model,
        ));
    }

    // Review history grouped by card.
    let mut revs_by_card: HashMap<i64, Vec<&AnkiRev>> = HashMap::new();
    for r in &anki_revs {
        revs_by_card.entry(r.cid).or_default().push(r);
    }

    // Card ordering → positions (new cards in Anki `due` order first).
    let mut order: Vec<&AnkiCard> = anki_cards.iter().collect();
    order.sort_by_key(|c| (c.ctype != 0, if c.ctype == 0 { c.due } else { 0 }, c.id));
    let position: HashMap<i64, i32> = order
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id, i as i32))
        .collect();

    let preset_by_id: HashMap<&str, &PresetRow> =
        presets.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut cards: Vec<CardRow> = Vec::new();
    let mut reviews: Vec<ReviewEntry> = Vec::new();
    let mut orphan_cards = 0u32;
    let mut cards_with_history = 0u32;
    for c in &anki_cards {
        let Some((note_id, mid)) = note_map.get(&c.nid) else {
            orphan_cards += 1;
            continue;
        };
        let nt = &note_types[model_index[mid]];
        let tpl_ord = if models.iter().any(|m| m.id == *mid && m.cloze) {
            0
        } else {
            clamp_i32(c.ord, 0, (nt.templates.len() as i32 - 1).max(0))
        };
        let ordinal = if models.iter().any(|m| m.id == *mid && m.cloze) {
            clamp_i32(c.ord, 0, 9999)
        } else {
            0
        };
        let template = nt
            .templates
            .iter()
            .find(|t| t.ordinal == tpl_ord)
            .unwrap_or(&nt.templates[0]);
        let deck_path = path_for_anki.get(&card_deck(c)).cloned();
        let deck = deck_path.as_ref().and_then(|p| deck_rows.get(p));
        let preset = deck
            .and_then(|d| preset_by_id.get(d.preset_id.as_str()).copied())
            .unwrap_or(&default_preset);
        let sched_preset = SchedulerPreset {
            desired_retention: preset.desired_retention,
            learning_steps: preset.learning_steps.iter().map(|&s| s as u32).collect(),
            relearning_steps: preset.relearning_steps.iter().map(|&s| s as u32).collect(),
            max_interval: preset.max_interval,
            fsrs_params: preset.fsrs_params.clone(),
        };
        let mut fields = heuristic_fields(c, crt, now_ms, preset.learning_steps.len());
        let mut history: Vec<&AnkiRev> = revs_by_card.get(&c.id).cloned().unwrap_or_default();
        history.sort_by_key(|r| r.id);
        if !history.is_empty() {
            if let Some(engine) = build_fsrs(&sched_preset) {
                cards_with_history += 1;
                let mut state = new_card_fields();
                let mut last_ms = i64::MIN;
                for r in &history {
                    let reviewed_at = if r.id <= last_ms { last_ms + 1 } else { r.id };
                    last_ms = reviewed_at;
                    let before = state.clone();
                    let result = schedule_fsrs_card(
                        &engine,
                        sched_preset.max_interval,
                        to_fsrs_card(&state),
                        r.ease as u8,
                        reviewed_at,
                    );
                    reviews.push(ReviewEntry {
                        id: new_id(),
                        card_id: String::new(), // filled below
                        reviewed_at,
                        rating: r.ease,
                        state_before: sched_str(&before).to_string(),
                        due_before: before.due,
                        stability_before: before.stability,
                        difficulty_before: before.difficulty,
                        last_review_before: before.last_review,
                        reps_before: i64::from(before.reps),
                        lapses_before: i64::from(before.lapses),
                        step_before: i64::from(before.learning_step),
                        elapsed_ms: r.time.clamp(0, 3_600_000),
                        interval_after: i64::from(result.interval_minutes),
                        buried_sibling_ids: Vec::new(),
                    });
                    state = result.fields;
                }
                fields = state;
            }
        }
        let card_id = new_id();
        for r in reviews.iter_mut().rev() {
            if !r.card_id.is_empty() {
                break;
            }
            r.card_id = card_id.clone();
        }
        let suspended = c.queue == -1;
        cards.push(CardRow {
            id: card_id,
            note_id: note_id.clone(),
            template_id: template.id.clone(),
            ordinal,
            deck_id: deck.map(|d| d.id.clone()),
            state: if suspended {
                "suspended".into()
            } else {
                sched_str(&fields).to_string()
            },
            due: fields.due,
            stability: fields.stability,
            difficulty: fields.difficulty,
            last_review: fields.last_review,
            reps: fields.reps as i32,
            lapses: fields.lapses as i32,
            position: position.get(&c.id).copied().unwrap_or(0),
            buried_until: None,
            flags: (c.flags & 7) as i32,
            sched_state: sched_str(&fields).to_string(),
            learning_step: fields.learning_step as i32,
        });
    }
    if orphan_cards > 0 {
        warnings.push(Warning::new(
            "cards_skipped",
            "Cards whose note is missing were skipped.",
            orphan_cards,
        ));
    }
    let _ = cards_with_history;

    let mut decks_vec: Vec<DeckRow> = deck_rows.into_values().collect();
    decks_vec.sort_by(|a, b| a.path.cmp(&b.path));
    // Only note types that are actually used.
    let used_types: HashSet<&str> = notes.iter().map(|n| n.note.note_type_id.as_str()).collect();
    note_types.retain(|t| used_types.contains(t.id.as_str()));
    // Only media that is actually referenced by a note.
    let refs = crate::collection::referenced_media(&notes);
    media_rows.retain(|m| refs.contains(&m.sha256));
    media_index.retain(|sha, _| refs.contains(sha));

    Ok(Parsed {
        collection: Collection {
            presets,
            note_types,
            decks: decks_vec,
            notes,
            cards,
            reviews,
            media: media_rows,
        },
        media: ApkgMedia {
            archive,
            index: media_index,
            limit: limits.media,
        },
        warnings,
        schema,
    })
}

pub fn basename(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

fn lookup(map: &HashMap<String, String>, raw: &str) -> Option<String> {
    let un = html_unescape(raw.trim());
    map.get(&un)
        .or_else(|| map.get(&percent_decode(&un)))
        .cloned()
}

fn sched_str(f: &SchedFields) -> &'static str {
    srep_study::store::convert::sched_state_to_str(f.sched_state)
}

/// Heuristic mapping of Anki card scheduling to FSRS fields (no history).
fn heuristic_fields(c: &AnkiCard, crt: i64, now_ms: i64, steps_len: usize) -> SchedFields {
    use srep_study::types::SchedState;
    let due_raw = if c.odid != 0 { c.odue } else { c.due };
    // Anki stores either a day number (relative to collection creation) or epoch seconds.
    let due_ms = |raw: i64| -> i64 {
        if raw > 100_000_000 {
            raw.saturating_mul(1000)
        } else {
            crt.saturating_add(raw.saturating_mul(86_400))
                .saturating_mul(1000)
        }
    };
    let ease_d = (5.0 - (c.factor as f64 - 2500.0) / 300.0).clamp(1.0, 10.0);
    match c.ctype {
        0 => SchedFields {
            sched_state: SchedState::New,
            due: now_ms,
            stability: 0.0,
            difficulty: 0.0,
            last_review: None,
            reps: 0,
            lapses: 0,
            learning_step: 0,
        },
        1 | 3 => {
            let rem = (c.left % 1000).max(0) as usize;
            let step = steps_len
                .saturating_sub(rem)
                .min(steps_len.saturating_sub(1));
            let due = due_ms(due_raw);
            SchedFields {
                sched_state: if c.ctype == 1 {
                    SchedState::Learning
                } else {
                    SchedState::Relearning
                },
                due,
                stability: (c.ivl.max(0) as f64).max(0.5),
                difficulty: ease_d,
                last_review: Some((due - 600_000).max(0)),
                reps: c.reps.max(1) as u32,
                lapses: c.lapses.max(0) as u32,
                learning_step: step as u32,
            }
        }
        _ => {
            let ivl_days = c.ivl.max(1);
            let due = due_ms(due_raw);
            SchedFields {
                sched_state: SchedState::Review,
                due,
                stability: ivl_days as f64,
                difficulty: ease_d,
                last_review: Some(due - ivl_days * DAY_MS),
                reps: c.reps.max(1) as u32,
                lapses: c.lapses.max(0) as u32,
                learning_step: 0,
            }
        }
    }
}
