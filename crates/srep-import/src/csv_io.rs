//! CSV / TSV / plain-text export and CSV / TSV import with column mapping.

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use srep_db::DbPool;
use srep_domain::builtin::{BASIC_ID, DEFAULT_PRESET_ID};
use srep_domain::core::card_plan::field_checksum;
use srep_domain::core::ids::{new_id, random_token};
use srep_domain::core::validation::MAX_FIELD_TEXT;
use srep_domain::store::DomainStore;
use srep_domain::types::{CardRow, DeckRow, NoteRow, NoteTypeWithTemplates};

use crate::collection::{Collection, NoteEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Csv,
    Tsv,
    /// Anki-style plain text: tab separated, fields then tags, no header.
    Text,
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

pub fn export(col: &Collection, format: TextFormat) -> Result<Vec<u8>> {
    let types: HashMap<&str, &NoteTypeWithTemplates> =
        col.note_types.iter().map(|t| (t.id.as_str(), t)).collect();
    let decks: HashMap<&str, &DeckRow> = col.decks.iter().map(|d| (d.id.as_str(), d)).collect();
    // Deck of a note = deck of its first card (cards are ordered by position).
    let mut note_deck: HashMap<&str, &str> = HashMap::new();
    for c in &col.cards {
        if let Some(d) = c.deck_id.as_deref().and_then(|id| decks.get(id)) {
            note_deck
                .entry(c.note_id.as_str())
                .or_insert(d.path.as_str());
        }
    }
    let live: Vec<&NoteEntry> = col
        .notes
        .iter()
        .filter(|n| n.note.deleted_at.is_none())
        .collect();
    let used_types: HashSet<&str> = live.iter().map(|n| n.note.note_type_id.as_str()).collect();
    let max_fields = live.iter().map(|n| n.note.fields.len()).max().unwrap_or(0);

    let mut out = Vec::new();
    match format {
        TextFormat::Text => {
            for n in &live {
                let mut cells: Vec<String> = n
                    .note
                    .fields
                    .iter()
                    .map(|f| {
                        f.replace('\t', " ")
                            .replace("\r\n", "<br>")
                            .replace(['\n', '\r'], "<br>")
                    })
                    .collect();
                cells.push(n.tags.join(" "));
                out.extend_from_slice(cells.join("\t").as_bytes());
                out.push(b'\n');
            }
        }
        TextFormat::Csv | TextFormat::Tsv => {
            let delim = if format == TextFormat::Csv {
                b','
            } else {
                b'\t'
            };
            let mut w = csv::WriterBuilder::new()
                .delimiter(delim)
                .flexible(true)
                .from_writer(&mut out);
            let mut header: Vec<String> = ["guid", "notetype", "deck", "tags"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            let single = if used_types.len() == 1 {
                used_types.iter().next().and_then(|id| types.get(id))
            } else {
                None
            };
            match single {
                Some(t) => header.extend(t.fields.iter().cloned()),
                None => header.extend((1..=max_fields).map(|i| format!("field{i}"))),
            }
            w.write_record(&header)?;
            for n in &live {
                let tname = types
                    .get(n.note.note_type_id.as_str())
                    .map(|t| t.name.as_str())
                    .unwrap_or("");
                let mut row = vec![
                    n.note.guid.clone(),
                    tname.to_string(),
                    note_deck
                        .get(n.note.id.as_str())
                        .copied()
                        .unwrap_or("")
                        .to_string(),
                    n.tags.join(" "),
                ];
                row.extend(n.note.fields.iter().cloned());
                w.write_record(&row)?;
            }
            w.flush()?;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CsvOptions {
    /// Target deck (required unless the file has a `deck` column).
    pub deck_id: Option<String>,
    /// Note type for every row (defaults to Basic).
    pub note_type_id: Option<String>,
    /// Whether the first row is a header (default true).
    pub header: Option<bool>,
    /// Comma-separated column mapping: a field name, `tags`, `guid`, `deck`,
    /// `notetype` (ignored) or `skip`.
    pub columns: Option<String>,
}

#[derive(Debug, Default)]
pub struct CsvParsed {
    pub collection: Collection,
    pub skipped_empty: u32,
    pub skipped_duplicates: u32,
    pub skipped_invalid: u32,
}

#[derive(Debug, Clone, PartialEq)]
enum Col {
    Field(usize),
    Tags,
    Guid,
    Deck,
    Skip,
}

pub async fn parse(
    pool: &DbPool,
    bytes: &[u8],
    format: TextFormat,
    opts: &CsvOptions,
    now_ms: i64,
) -> Result<CsvParsed> {
    let store = DomainStore::new(pool);
    let nt_id = opts.note_type_id.as_deref().unwrap_or(BASIC_ID);
    let note_type = store
        .get_note_type(nt_id)
        .await?
        .ok_or_else(|| anyhow!("note_type_not_found"))?;
    let decks = store.list_decks().await?;
    let default_deck = match opts.deck_id.as_deref() {
        Some(id) => Some(
            decks
                .iter()
                .find(|d| d.id == id)
                .cloned()
                .ok_or_else(|| anyhow!("deck_not_found"))?,
        ),
        None => None,
    };

    let text = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
        .map_err(|_| anyhow!("invalid_encoding"))?;
    let delim = if format == TextFormat::Csv {
        b','
    } else {
        b'\t'
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut records = reader.records();

    let has_header = opts.header.unwrap_or(format != TextFormat::Text);
    let first = match records.next() {
        Some(r) => r.map_err(|e| anyhow!("invalid_csv: {e}"))?,
        None => bail!("empty_file"),
    };
    let mut pending_first = Some(first.clone());
    let mapping: Vec<Col> = if let Some(spec) = opts.columns.as_deref() {
        parse_mapping(spec, &note_type)?
    } else if has_header {
        header_mapping(&first, &note_type)
    } else {
        // Headerless: fields in order, extra columns skipped.
        (0..first.len())
            .map(|i| {
                if i < note_type.fields.len() {
                    Col::Field(i)
                } else {
                    Col::Skip
                }
            })
            .collect()
    };
    if has_header {
        pending_first = None;
    }
    if !mapping.iter().any(|c| matches!(c, Col::Field(_))) {
        bail!("no_field_columns");
    }
    if default_deck.is_none() && !mapping.contains(&Col::Deck) {
        bail!("deck_required");
    }

    // Existing sort-field checksums for duplicate detection.
    let mut seen: HashSet<String> = {
        let mut tx = crate::sql::AnyTx::begin(pool, true).await?;
        let rows = tx
            .fetch(
                "SELECT checksum FROM note WHERE note_type_id = ? AND deleted_at IS NULL",
                &[crate::sql::Val::text(&note_type.id)],
            )
            .await?;
        tx.rollback().await?;
        rows.iter()
            .map(|r| r.s("checksum"))
            .collect::<Result<_>>()?
    };

    let mut parsed = CsvParsed::default();
    let mut deck_paths: Vec<String> = Vec::new();
    let mut note_decks: Vec<(usize, String)> = Vec::new(); // (note index, deck path)
    let sort_idx = note_type.sort_field_idx as usize;
    let mut notes: Vec<NoteEntry> = Vec::new();

    let mut next_record = move || -> Option<Result<csv::StringRecord>> {
        if let Some(r) = pending_first.take() {
            return Some(Ok(r));
        }
        records
            .next()
            .map(|r| r.map_err(|e| anyhow!("invalid_csv: {e}")))
    };
    while let Some(rec) = next_record() {
        let rec = rec?;
        let mut fields = vec![String::new(); note_type.fields.len()];
        let mut tags: Vec<String> = Vec::new();
        let mut guid: Option<String> = None;
        let mut deck: Option<String> = None;
        for (i, cell) in rec.iter().enumerate() {
            match mapping.get(i) {
                Some(Col::Field(idx)) => fields[*idx] = cell.to_string(),
                Some(Col::Tags) => tags.extend(
                    cell.split(|c: char| c.is_whitespace() || c == ',')
                        .filter(|t| !t.is_empty())
                        .map(str::to_string),
                ),
                Some(Col::Guid) if !cell.trim().is_empty() => guid = Some(cell.trim().to_string()),
                Some(Col::Deck) if !cell.trim().is_empty() => deck = Some(cell.trim().to_string()),
                _ => {}
            }
        }
        if fields.iter().all(|f| f.trim().is_empty()) {
            parsed.skipped_empty += 1;
            continue;
        }
        if fields.iter().any(|f| f.len() > MAX_FIELD_TEXT) {
            parsed.skipped_invalid += 1;
            continue;
        }
        let checksum = field_checksum(fields.get(sort_idx).map(String::as_str).unwrap_or(""));
        if !seen.insert(checksum.clone()) {
            parsed.skipped_duplicates += 1;
            continue;
        }
        let deck_path = match (&deck, &default_deck) {
            (Some(p), _) => p.clone(),
            (None, Some(d)) => d.path.clone(),
            (None, None) => {
                parsed.skipped_invalid += 1;
                continue;
            }
        };
        if deck.is_some() && !valid_deck_path(&deck_path) {
            parsed.skipped_invalid += 1;
            continue;
        }
        tags.sort();
        tags.dedup();
        note_decks.push((notes.len(), deck_path.clone()));
        if !deck_paths.contains(&deck_path) {
            deck_paths.push(deck_path);
        }
        notes.push(NoteEntry {
            note: NoteRow {
                id: new_id(),
                note_type_id: note_type.id.clone(),
                guid: guid.unwrap_or_else(|| random_token(12)),
                fields,
                created_at: now_ms,
                updated_at: now_ms,
                checksum,
                deleted_at: None,
            },
            tags,
        });
    }

    // Decks: every needed path (and ancestors) goes in the plan; the applier
    // merges by path with decks that already exist.
    let existing: HashMap<&str, &DeckRow> = decks.iter().map(|d| (d.path.as_str(), d)).collect();
    let mut plan_decks: HashMap<String, DeckRow> = HashMap::new();
    for path in &deck_paths {
        let mut acc = String::new();
        let mut parent: Option<String> = None;
        for seg in path.split("::") {
            if !acc.is_empty() {
                acc.push_str("::");
            }
            acc.push_str(seg);
            let id = if let Some(d) = plan_decks.get(&acc) {
                d.id.clone()
            } else {
                let row = match existing.get(acc.as_str()) {
                    Some(d) => (*d).clone(),
                    None => DeckRow {
                        id: new_id(),
                        parent_id: parent.clone(),
                        name: seg.to_string(),
                        path: acc.clone(),
                        preset_id: DEFAULT_PRESET_ID.to_string(),
                        description: String::new(),
                        archived_at: None,
                    },
                };
                let id = row.id.clone();
                plan_decks.insert(acc.clone(), row);
                id
            };
            parent = Some(id);
        }
    }

    let mut cards: Vec<CardRow> = Vec::new();
    for (idx, path) in &note_decks {
        let entry = &notes[*idx];
        let deck_id = plan_decks.get(path).map(|d| d.id.clone());
        for (template_id, ordinal) in plan_cards(&note_type, &entry.note.fields) {
            cards.push(CardRow {
                id: new_id(),
                note_id: entry.note.id.clone(),
                template_id,
                ordinal,
                deck_id: deck_id.clone(),
                state: "new".into(),
                due: now_ms,
                stability: 0.0,
                difficulty: 0.0,
                last_review: None,
                reps: 0,
                lapses: 0,
                position: cards.len() as i32,
                buried_until: None,
                flags: 0,
                sched_state: "new".into(),
                learning_step: 0,
            });
        }
    }

    let mut decks_vec: Vec<DeckRow> = plan_decks.into_values().collect();
    decks_vec.sort_by(|a, b| a.path.cmp(&b.path));
    parsed.collection = Collection {
        presets: Vec::new(),
        note_types: vec![note_type],
        decks: decks_vec,
        notes,
        cards,
        reviews: Vec::new(),
        media: Vec::new(),
    };
    Ok(parsed)
}

fn valid_deck_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .split("::")
            .all(|s| srep_domain::core::validation::validate_deck_name(s).is_some_and(|n| n == s))
}

fn parse_mapping(spec: &str, nt: &NoteTypeWithTemplates) -> Result<Vec<Col>> {
    spec.split(',')
        .map(|raw| {
            let token = raw.trim();
            let lower = token.to_lowercase();
            Ok(match lower.as_str() {
                "" | "skip" | "notetype" => Col::Skip,
                "tags" => Col::Tags,
                "guid" => Col::Guid,
                "deck" => Col::Deck,
                _ => Col::Field(
                    nt.fields
                        .iter()
                        .position(|f| f.to_lowercase() == lower)
                        .ok_or_else(|| anyhow!("unknown_column: {token}"))?,
                ),
            })
        })
        .collect()
}

fn header_mapping(header: &csv::StringRecord, nt: &NoteTypeWithTemplates) -> Vec<Col> {
    let mut used: HashSet<usize> = HashSet::new();
    header
        .iter()
        .map(|h| {
            let lower = h.trim().to_lowercase();
            match lower.as_str() {
                "tags" => Col::Tags,
                "guid" => Col::Guid,
                "deck" => Col::Deck,
                _ => match nt
                    .fields
                    .iter()
                    .position(|f| f.to_lowercase() == lower)
                    .or_else(|| {
                        // Generic `fieldN` headers from our own export.
                        lower
                            .strip_prefix("field")
                            .and_then(|n| n.parse::<usize>().ok())
                            .filter(|n| *n >= 1 && *n <= nt.fields.len())
                            .map(|n| n - 1)
                    }) {
                    Some(i) if used.insert(i) => Col::Field(i),
                    _ => Col::Skip,
                },
            }
        })
        .collect()
}

/// Distinct `{{cN::` indices in a cloze field.
pub fn cloze_indices(text: &str) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' && bytes[i + 2] == b'c' {
            let mut j = i + 3;
            let mut n: u32 = 0;
            let mut digits = 0;
            while j < bytes.len() && bytes[j].is_ascii_digit() && digits < 4 {
                n = n * 10 + u32::from(bytes[j] - b'0');
                j += 1;
                digits += 1;
            }
            if digits > 0 && n > 0 && text[j..].starts_with("::") && !out.contains(&n) {
                out.push(n);
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    out.sort_unstable();
    out
}

/// Cards a note should have: normal templates with a non-blank rendered front,
/// and one card per distinct cloze index for cloze templates.
pub fn plan_cards(nt: &NoteTypeWithTemplates, fields: &[String]) -> Vec<(String, i32)> {
    let value = |name: &str| -> String {
        nt.fields
            .iter()
            .position(|f| f == name)
            .and_then(|i| fields.get(i).cloned())
            .unwrap_or_default()
    };
    let mut tpls: Vec<_> = nt.templates.iter().collect();
    tpls.sort_by_key(|t| t.ordinal);
    let mut out = Vec::new();
    for t in tpls {
        if let Some(start) = t.front_tpl.find("{{cloze:") {
            let rest = &t.front_tpl[start + 8..];
            let name = rest.split("}}").next().unwrap_or("");
            for n in cloze_indices(&value(name)) {
                out.push((t.id.clone(), n as i32 - 1));
            }
            continue;
        }
        let mut rendered = t.front_tpl.clone();
        for f in &nt.fields {
            rendered = rendered.replace(&format!("{{{{{f}}}}}"), &value(f));
        }
        if !rendered
            .chars()
            .all(|c| c.is_whitespace() || c == '\u{00a0}')
        {
            out.push((t.id.clone(), 0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloze_indices_found_and_deduped() {
        assert_eq!(
            cloze_indices("{{c1::a}} {{c2::b::hint}} {{c1::c}} {{x::no}}"),
            vec![1, 2]
        );
        assert!(cloze_indices("plain").is_empty());
    }
}
