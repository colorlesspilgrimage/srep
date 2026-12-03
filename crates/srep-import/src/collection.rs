//! In-memory collection model shared by every importer/exporter, plus the
//! database reader (export) and writer (import apply).

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use srep_db::DbPool;
use srep_domain::builtin::DEFAULT_PRESET_ID;
use srep_domain::core::deck_paths::subtree_ids;
use srep_domain::core::ids::new_id;
use srep_domain::store::DomainStore;
use srep_domain::types::{
    CardRow, DeckRow, MediaRow, NoteRow, NoteTypeWithTemplates, PresetRow, TemplateRow,
};

use crate::sql::{AnyRow, AnyTx, Val};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteEntry {
    #[serde(flatten)]
    pub note: NoteRow,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewEntry {
    pub id: String,
    pub card_id: String,
    pub reviewed_at: i64,
    pub rating: i64,
    pub state_before: String,
    pub due_before: i64,
    pub stability_before: f64,
    pub difficulty_before: f64,
    pub last_review_before: Option<i64>,
    pub reps_before: i64,
    pub lapses_before: i64,
    pub step_before: i64,
    pub elapsed_ms: i64,
    pub interval_after: i64,
    pub buried_sibling_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub presets: Vec<PresetRow>,
    pub note_types: Vec<NoteTypeWithTemplates>,
    pub decks: Vec<DeckRow>,
    pub notes: Vec<NoteEntry>,
    pub cards: Vec<CardRow>,
    pub reviews: Vec<ReviewEntry>,
    pub media: Vec<MediaRow>,
}

/// Supplies media bytes by content hash while applying an import.
pub trait MediaSource: Send {
    fn load(&mut self, row: &MediaRow) -> Result<Vec<u8>>;
}

pub struct NoMedia;

impl MediaSource for NoMedia {
    fn load(&mut self, row: &MediaRow) -> Result<Vec<u8>> {
        Err(anyhow!("no media source for {}", row.sha256))
    }
}

// ---------------------------------------------------------------------------
// Reading (export)
// ---------------------------------------------------------------------------

/// Read the collection (optionally limited to a deck subtree) from the database.
pub async fn read_collection(pool: &DbPool, deck_id: Option<&str>) -> Result<Collection> {
    let store = DomainStore::new(pool);
    let mut presets = store.list_presets().await?;
    let mut note_types = store.list_note_types().await?;
    let mut decks = store.list_decks().await?;

    let mut tx = AnyTx::begin(pool, true).await?;
    let mut cards: Vec<CardRow> = tx
        .fetch("SELECT * FROM card ORDER BY position, id", &[])
        .await?
        .iter()
        .map(card_from_row)
        .collect::<Result<_>>()?;
    let note_rows = tx
        .fetch("SELECT * FROM note ORDER BY created_at, id", &[])
        .await?;
    let tag_rows = tx
        .fetch(
            "SELECT note_id, tag FROM note_tag ORDER BY note_id, tag",
            &[],
        )
        .await?;
    let review_rows = tx
        .fetch("SELECT * FROM review_log ORDER BY reviewed_at, id", &[])
        .await?;
    let media_rows = tx.fetch("SELECT * FROM media ORDER BY sha256", &[]).await?;
    tx.rollback().await?;

    let mut tags: HashMap<String, Vec<String>> = HashMap::new();
    for r in &tag_rows {
        tags.entry(r.s("note_id")?).or_default().push(r.s("tag")?);
    }
    let mut notes: Vec<NoteEntry> = Vec::with_capacity(note_rows.len());
    for r in &note_rows {
        let fields: Vec<String> = serde_json::from_value(r.j("fields")?)?;
        let note = NoteRow {
            id: r.s("id")?,
            note_type_id: r.s("note_type_id")?,
            guid: r.s("guid")?,
            fields,
            created_at: r.i("created_at")?,
            updated_at: r.i("updated_at")?,
            checksum: r.s("checksum")?,
            deleted_at: r.oi("deleted_at")?,
        };
        let t = tags.remove(&note.id).unwrap_or_default();
        notes.push(NoteEntry { note, tags: t });
    }
    let mut reviews: Vec<ReviewEntry> = Vec::with_capacity(review_rows.len());
    for r in &review_rows {
        let ids: Vec<String> = serde_json::from_value(r.j("buried_sibling_ids")?)?;
        reviews.push(ReviewEntry {
            id: r.s("id")?,
            card_id: r.s("card_id")?,
            reviewed_at: r.i("reviewed_at")?,
            rating: r.i("rating")?,
            state_before: r.s("state_before")?,
            due_before: r.i("due_before")?,
            stability_before: r.f("stability_before")?,
            difficulty_before: r.f("difficulty_before")?,
            last_review_before: r.oi("last_review_before")?,
            reps_before: r.i("reps_before")?,
            lapses_before: r.i("lapses_before")?,
            step_before: r.i("step_before")?,
            elapsed_ms: r.i("elapsed_ms")?,
            interval_after: r.i("interval_after")?,
            buried_sibling_ids: ids,
        });
    }
    let mut media: Vec<MediaRow> = Vec::with_capacity(media_rows.len());
    for r in &media_rows {
        media.push(MediaRow {
            id: r.s("id")?,
            sha256: r.s("sha256")?,
            mime: r.s("mime")?,
            size: r.i("size")?,
            original_name: r.s("original_name")?,
        });
    }

    if let Some(root) = deck_id {
        if !decks.iter().any(|d| d.id == root) {
            return Err(anyhow!("deck_not_found"));
        }
        let keep_decks: HashSet<String> = subtree_ids(&decks, root).into_iter().collect();
        cards.retain(|c| c.deck_id.as_ref().is_some_and(|d| keep_decks.contains(d)));
        let keep_notes: HashSet<&str> = cards.iter().map(|c| c.note_id.as_str()).collect();
        notes.retain(|n| keep_notes.contains(n.note.id.as_str()));
        let keep_cards: HashSet<&str> = cards.iter().map(|c| c.id.as_str()).collect();
        reviews.retain(|r| keep_cards.contains(r.card_id.as_str()));
        let keep_types: HashSet<&str> =
            notes.iter().map(|n| n.note.note_type_id.as_str()).collect();
        note_types.retain(|t| keep_types.contains(t.id.as_str()));
        // Keep ancestors so the exported tree stays connected.
        let mut keep: HashSet<String> = keep_decks;
        let by_id: HashMap<&str, &DeckRow> = decks.iter().map(|d| (d.id.as_str(), d)).collect();
        let mut cursor = by_id.get(root).and_then(|d| d.parent_id.clone());
        while let Some(pid) = cursor {
            keep.insert(pid.clone());
            cursor = by_id.get(pid.as_str()).and_then(|d| d.parent_id.clone());
        }
        decks.retain(|d| keep.contains(&d.id));
        let keep_presets: HashSet<&str> = decks.iter().map(|d| d.preset_id.as_str()).collect();
        presets.retain(|p| keep_presets.contains(p.id.as_str()));
        let referenced = referenced_media(&notes);
        media.retain(|m| referenced.contains(&m.sha256));
    }

    Ok(Collection {
        presets,
        note_types,
        decks,
        notes,
        cards,
        reviews,
        media,
    })
}

fn card_from_row(r: &AnyRow) -> Result<CardRow> {
    Ok(CardRow {
        id: r.s("id")?,
        note_id: r.s("note_id")?,
        template_id: r.s("template_id")?,
        ordinal: r.i("ordinal")? as i32,
        deck_id: r.os("deck_id")?,
        state: r.s("state")?,
        due: r.i("due")?,
        stability: r.f("stability")?,
        difficulty: r.f("difficulty")?,
        last_review: r.oi("last_review")?,
        reps: r.i("reps")? as i32,
        lapses: r.i("lapses")? as i32,
        position: r.i("position")? as i32,
        buried_until: r.oi("buried_until")?,
        flags: r.i("flags")? as i32,
        sched_state: r.s("sched_state")?,
        learning_step: r.i("learning_step")? as i32,
    })
}

/// `{{media:<sha256>}}` tokens referenced from note fields.
pub fn referenced_media(notes: &[NoteEntry]) -> HashSet<String> {
    let mut out = HashSet::new();
    for n in notes {
        for f in &n.note.fields {
            let mut rest = f.as_str();
            while let Some(i) = rest.find("{{media:") {
                let tail = &rest[i + 8..];
                if let Some(end) = tail.find("}}") {
                    out.insert(tail[..end].to_string());
                    rest = &tail[end + 2..];
                } else {
                    break;
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Writing (import apply)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApplyStats {
    pub presets: u32,
    pub note_types: u32,
    pub decks: u32,
    pub notes: u32,
    pub cards: u32,
    pub reviews: u32,
    pub media: u32,
    pub skipped_notes: u32,
    pub skipped_cards: u32,
    pub skipped_reviews: u32,
    pub reused_presets: u32,
    pub reused_note_types: u32,
    pub merged_decks: u32,
    pub renamed_note_types: u32,
    pub skipped_media: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct ApplyOptions {
    /// Roll the transaction back instead of committing (dry run).
    pub dry_run: bool,
    /// Import `review_log` rows.
    pub history: bool,
    /// Allow `image/svg+xml` media (native archives only).
    pub allow_svg: bool,
}

pub async fn apply_collection(
    pool: &DbPool,
    media_dir: &std::path::Path,
    col: &Collection,
    media: &mut dyn MediaSource,
    opts: ApplyOptions,
) -> Result<ApplyStats> {
    // Media is read, verified and written before the transaction opens: that
    // is most of the work in a large import, and holding the write lock
    // (SQLite allows one writer) for all of it would stall every other write.
    let staged = stage_media(media_dir, &col.media, media, opts).await?;
    let result = async {
        let mut tx = AnyTx::begin(pool, false).await?;
        match apply_inner(&mut tx, col, &staged, opts).await {
            Ok(stats) => {
                if opts.dry_run {
                    tx.rollback().await?;
                } else {
                    tx.commit().await?;
                }
                Ok(stats)
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }
    .await;
    if result.is_err() {
        // The import did not happen, so do not leave the files it just wrote.
        for sha in &staged.created {
            let _ = tokio::fs::remove_file(media_path(media_dir, sha)).await;
        }
    }
    result
}

fn media_path(dir: &std::path::Path, sha: &str) -> std::path::PathBuf {
    dir.join(&sha[..2]).join(sha)
}

/// Media that passed verification: its row, sniffed type and size.
struct StagedMedia<'a> {
    row: &'a MediaRow,
    mime: &'static str,
    size: i64,
}

struct Staged<'a> {
    ok: Vec<StagedMedia<'a>>,
    skipped: u32,
    /// Hashes of files this run wrote (they did not exist before).
    created: Vec<String>,
}

async fn stage_media<'a>(
    media_dir: &std::path::Path,
    rows: &'a [MediaRow],
    source: &mut dyn MediaSource,
    opts: ApplyOptions,
) -> Result<Staged<'a>> {
    let mut staged = Staged {
        ok: Vec::with_capacity(rows.len()),
        skipped: 0,
        created: Vec::new(),
    };
    let result = async {
        for m in rows {
            let Some((bytes, mime)) = crate::blocking(|| load_verified(source, m, opts)) else {
                staged.skipped += 1;
                continue;
            };
            if !opts.dry_run {
                let existed = tokio::fs::try_exists(media_path(media_dir, &m.sha256))
                    .await
                    .unwrap_or(false);
                srep_domain::media_fs::write_media(media_dir, &m.sha256, &bytes).await?;
                if !existed {
                    staged.created.push(m.sha256.clone());
                }
            }
            staged.ok.push(StagedMedia {
                row: m,
                mime,
                size: bytes.len() as i64,
            });
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        for sha in &staged.created {
            let _ = tokio::fs::remove_file(media_path(media_dir, sha)).await;
        }
        return Err(e);
    }
    Ok(staged)
}

/// The media bytes and sniffed type, or `None` when the item is skipped (bad
/// hash, unreadable, unsupported type).
fn load_verified(
    source: &mut dyn MediaSource,
    m: &MediaRow,
    opts: ApplyOptions,
) -> Option<(Vec<u8>, &'static str)> {
    use sha2::{Digest, Sha256};
    if !srep_domain::core::media_rules::is_sha256_hex(&m.sha256) {
        return None;
    }
    let bytes = source.load(m).ok()?;
    if hex::encode(Sha256::digest(&bytes)) != m.sha256 {
        return None;
    }
    let mime = crate::mime::sniff(&bytes)?;
    if mime == "image/svg+xml" && !opts.allow_svg {
        return None;
    }
    Some((bytes, mime))
}

async fn apply_inner(
    tx: &mut AnyTx,
    col: &Collection,
    staged: &Staged<'_>,
    opts: ApplyOptions,
) -> Result<ApplyStats> {
    let mut stats = ApplyStats::default();

    // ---- presets ----------------------------------------------------------
    let rows = tx.fetch("SELECT id, name FROM deck_preset", &[]).await?;
    let mut preset_ids: HashSet<String> = HashSet::new();
    let mut preset_names: HashMap<String, String> = HashMap::new();
    for r in &rows {
        preset_ids.insert(r.s("id")?);
        preset_names.insert(r.s("name")?, r.s("id")?);
    }
    let mut preset_map: HashMap<String, String> = HashMap::new();
    for p in &col.presets {
        if preset_ids.contains(&p.id) {
            preset_map.insert(p.id.clone(), p.id.clone());
            stats.reused_presets += 1;
        } else if let Some(existing) = preset_names.get(&p.name) {
            preset_map.insert(p.id.clone(), existing.clone());
            stats.reused_presets += 1;
        } else {
            tx.exec(
                "INSERT INTO deck_preset (id, name, new_per_day, reviews_per_day, desired_retention, \
                 learning_steps, relearning_steps, max_interval, fsrs_params, bury_siblings, new_order) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                &[
                    Val::text(&p.id),
                    Val::text(&p.name),
                    Val::int(p.new_per_day),
                    Val::int(p.reviews_per_day),
                    Val::Real(p.desired_retention),
                    Val::Json(serde_json::to_string(&p.learning_steps)?),
                    Val::Json(serde_json::to_string(&p.relearning_steps)?),
                    Val::int(p.max_interval),
                    Val::Json(serde_json::to_string(&p.fsrs_params)?),
                    Val::Bool(p.bury_siblings),
                    Val::text(&p.new_order),
                ],
            )
            .await?;
            preset_ids.insert(p.id.clone());
            preset_names.insert(p.name.clone(), p.id.clone());
            preset_map.insert(p.id.clone(), p.id.clone());
            stats.presets += 1;
        }
    }

    // ---- note types + templates --------------------------------------------
    let nt_rows = tx
        .fetch("SELECT id, name, fields FROM note_type", &[])
        .await?;
    let mut nt_ids: HashSet<String> = HashSet::new();
    let mut nt_by_name: HashMap<String, (String, Vec<String>)> = HashMap::new();
    for r in &nt_rows {
        let fields: Vec<String> = serde_json::from_value(r.j("fields")?)?;
        nt_ids.insert(r.s("id")?);
        nt_by_name.insert(r.s("name")?, (r.s("id")?, fields));
    }
    let tpl_rows = tx
        .fetch(
            "SELECT id, note_type_id, ordinal, front_tpl FROM card_template",
            &[],
        )
        .await?;
    let mut tpl_ids: HashSet<String> = HashSet::new();
    let mut tpl_by_nt: HashMap<String, HashMap<i64, (String, String)>> = HashMap::new();
    for r in &tpl_rows {
        let id = r.s("id")?;
        tpl_ids.insert(id.clone());
        tpl_by_nt
            .entry(r.s("note_type_id")?)
            .or_default()
            .insert(r.i("ordinal")?, (id, r.s("front_tpl")?));
    }
    let mut nt_map: HashMap<String, String> = HashMap::new();
    let mut tpl_map: HashMap<String, String> = HashMap::new();
    for nt in &col.note_types {
        // Same id already present: reuse it.
        let reuse = if nt_ids.contains(&nt.id) {
            Some(nt.id.clone())
        } else {
            nt_by_name
                .get(&nt.name)
                .filter(|(id, fields)| {
                    // Reuse only when the layout is compatible: same fields and
                    // the same card-generating front templates.
                    *fields == nt.fields
                        && tpl_by_nt.get(id).is_some_and(|m| {
                            m.len() == nt.templates.len()
                                && nt.templates.iter().all(|t| {
                                    m.get(&(t.ordinal as i64))
                                        .is_some_and(|(_, front)| *front == t.front_tpl)
                                })
                        })
                })
                .map(|(id, _)| id.clone())
        };
        if let Some(existing_id) = reuse {
            nt_map.insert(nt.id.clone(), existing_id.clone());
            if let Some(existing_tpls) = tpl_by_nt.get(&existing_id) {
                for t in &nt.templates {
                    if let Some((eid, _)) = existing_tpls.get(&(t.ordinal as i64)) {
                        tpl_map.insert(t.id.clone(), eid.clone());
                    }
                }
            }
            stats.reused_note_types += 1;
            continue;
        }
        let mut name = nt.name.clone();
        if nt_by_name.contains_key(&name) {
            let mut n = 1;
            loop {
                let candidate = if n == 1 {
                    format!("{} (imported)", nt.name)
                } else {
                    format!("{} (imported {n})", nt.name)
                };
                if !nt_by_name.contains_key(&candidate) {
                    name = candidate;
                    break;
                }
                n += 1;
            }
            stats.renamed_note_types += 1;
        }
        let new_nt_id = if nt_ids.contains(&nt.id) {
            new_id()
        } else {
            nt.id.clone()
        };
        tx.exec(
            "INSERT INTO note_type (id, name, fields, css_class, sort_field_idx) VALUES (?,?,?,?,?)",
            &[
                Val::text(&new_nt_id),
                Val::text(&name),
                Val::Json(serde_json::to_string(&nt.fields)?),
                Val::text(&nt.css_class),
                Val::int(nt.sort_field_idx),
            ],
        )
        .await?;
        let mut tpls: Vec<&TemplateRow> = nt.templates.iter().collect();
        tpls.sort_by_key(|t| t.ordinal);
        let mut new_tpls: HashMap<i64, (String, String)> = HashMap::new();
        for t in tpls {
            let new_tid = if tpl_ids.contains(&t.id) {
                new_id()
            } else {
                t.id.clone()
            };
            tx.exec(
                "INSERT INTO card_template (id, note_type_id, name, ordinal, front_tpl, back_tpl) \
                 VALUES (?,?,?,?,?,?)",
                &[
                    Val::text(&new_tid),
                    Val::text(&new_nt_id),
                    Val::text(&t.name),
                    Val::int(t.ordinal),
                    Val::text(&t.front_tpl),
                    Val::text(&t.back_tpl),
                ],
            )
            .await?;
            tpl_ids.insert(new_tid.clone());
            tpl_map.insert(t.id.clone(), new_tid.clone());
            new_tpls.insert(t.ordinal as i64, (new_tid, t.front_tpl.clone()));
        }
        nt_ids.insert(new_nt_id.clone());
        nt_by_name.insert(name, (new_nt_id.clone(), nt.fields.clone()));
        tpl_by_nt.insert(new_nt_id.clone(), new_tpls);
        nt_map.insert(nt.id.clone(), new_nt_id);
        stats.note_types += 1;
    }

    // ---- decks ---------------------------------------------------------------
    let deck_rows = tx.fetch("SELECT id, path FROM deck", &[]).await?;
    let mut deck_ids: HashSet<String> = HashSet::new();
    let mut deck_by_path: HashMap<String, String> = HashMap::new();
    for r in &deck_rows {
        deck_ids.insert(r.s("id")?);
        deck_by_path.insert(r.s("path")?, r.s("id")?);
    }
    let mut ordered: Vec<&DeckRow> = col.decks.iter().collect();
    ordered.sort_by_key(|d| (d.path.matches("::").count(), d.path.clone()));
    let mut deck_map: HashMap<String, String> = HashMap::new();
    for d in ordered {
        if let Some(existing) = deck_by_path.get(&d.path) {
            deck_map.insert(d.id.clone(), existing.clone());
            stats.merged_decks += 1;
            continue;
        }
        let parent = d
            .parent_id
            .as_ref()
            .map(|p| deck_map.get(p).cloned().unwrap_or_else(|| p.clone()));
        let preset = preset_map
            .get(&d.preset_id)
            .cloned()
            .or_else(|| {
                preset_ids
                    .contains(&d.preset_id)
                    .then(|| d.preset_id.clone())
            })
            .unwrap_or_else(|| DEFAULT_PRESET_ID.to_string());
        let new_deck_id = if deck_ids.contains(&d.id) {
            new_id()
        } else {
            d.id.clone()
        };
        tx.exec(
            "INSERT INTO deck (id, parent_id, name, path, preset_id, description, archived_at) \
             VALUES (?,?,?,?,?,?,?)",
            &[
                Val::text(&new_deck_id),
                Val::OptText(parent),
                Val::text(&d.name),
                Val::text(&d.path),
                Val::text(&preset),
                Val::text(&d.description),
                Val::OptInt(d.archived_at),
            ],
        )
        .await?;
        deck_ids.insert(new_deck_id.clone());
        deck_by_path.insert(d.path.clone(), new_deck_id.clone());
        deck_map.insert(d.id.clone(), new_deck_id);
        stats.decks += 1;
    }

    // ---- media ---------------------------------------------------------------
    for m in &staged.ok {
        tx.exec(
            "INSERT INTO media (id, sha256, mime, size, original_name) VALUES (?,?,?,?,?) \
             ON CONFLICT (sha256) DO NOTHING",
            &[
                Val::text(new_id()),
                Val::text(&m.row.sha256),
                Val::text(m.mime),
                Val::Int(m.size),
                Val::text(srep_domain::core::media_rules::sanitize_original_name(
                    &m.row.original_name,
                )),
            ],
        )
        .await?;
        stats.media += 1;
    }
    stats.skipped_media += staged.skipped;

    // ---- notes, tags, cards ---------------------------------------------------
    let guid_rows = tx.fetch("SELECT guid, id FROM note", &[]).await?;
    let mut guids: HashSet<String> = HashSet::new();
    let mut note_ids: HashSet<String> = HashSet::new();
    for r in &guid_rows {
        guids.insert(r.s("guid")?);
        note_ids.insert(r.s("id")?);
    }
    let card_rows = tx.fetch("SELECT id FROM card", &[]).await?;
    let mut card_ids: HashSet<String> = HashSet::new();
    for r in &card_rows {
        card_ids.insert(r.s("id")?);
    }
    let base_position: i64 = tx
        .fetch("SELECT COALESCE(MAX(position), -1) + 1 AS p FROM card", &[])
        .await?
        .first()
        .map(|r| r.i("p"))
        .transpose()?
        .unwrap_or(0);

    let mut note_map: HashMap<String, String> = HashMap::new();
    for entry in &col.notes {
        let n = &entry.note;
        if guids.contains(&n.guid) {
            stats.skipped_notes += 1;
            continue;
        }
        let new_note_id = if note_ids.contains(&n.id) {
            new_id()
        } else {
            n.id.clone()
        };
        let nt = nt_map
            .get(&n.note_type_id)
            .cloned()
            .unwrap_or_else(|| n.note_type_id.clone());
        tx.exec(
            "INSERT INTO note (id, note_type_id, guid, fields, created_at, updated_at, checksum, deleted_at) \
             VALUES (?,?,?,?,?,?,?,?)",
            &[
                Val::text(&new_note_id),
                Val::text(&nt),
                Val::text(&n.guid),
                Val::Json(serde_json::to_string(&n.fields)?),
                Val::Int(n.created_at),
                Val::Int(n.updated_at),
                Val::text(&n.checksum),
                Val::OptInt(n.deleted_at),
            ],
        )
        .await?;
        let mut seen = HashSet::new();
        for tag in &entry.tags {
            if seen.insert(tag.as_str()) {
                tx.exec(
                    "INSERT INTO note_tag (note_id, tag) VALUES (?,?)",
                    &[Val::text(&new_note_id), Val::text(tag)],
                )
                .await?;
            }
        }
        guids.insert(n.guid.clone());
        note_ids.insert(new_note_id.clone());
        note_map.insert(n.id.clone(), new_note_id);
        stats.notes += 1;
    }

    let mut card_map: HashMap<String, String> = HashMap::new();
    for c in &col.cards {
        let Some(note_id) = note_map.get(&c.note_id) else {
            stats.skipped_cards += 1;
            continue;
        };
        let template = tpl_map
            .get(&c.template_id)
            .cloned()
            .unwrap_or_else(|| c.template_id.clone());
        let deck = c
            .deck_id
            .as_ref()
            .map(|d| deck_map.get(d).cloned().unwrap_or_else(|| d.clone()));
        let new_card_id = if card_ids.contains(&c.id) {
            new_id()
        } else {
            c.id.clone()
        };
        let affected = tx
            .exec(
                "INSERT INTO card (id, note_id, template_id, ordinal, deck_id, state, due, stability, difficulty, \
                 last_review, reps, lapses, position, buried_until, flags, sched_state, learning_step) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
                 ON CONFLICT (note_id, template_id, ordinal) DO NOTHING",
                &[
                    Val::text(&new_card_id),
                    Val::text(note_id),
                    Val::text(&template),
                    Val::int(c.ordinal),
                    Val::OptText(deck),
                    Val::text(&c.state),
                    Val::Int(c.due),
                    Val::Real(c.stability),
                    Val::Real(c.difficulty),
                    Val::OptInt(c.last_review),
                    Val::int(c.reps),
                    Val::int(c.lapses),
                    Val::Int(base_position + i64::from(c.position)),
                    Val::OptInt(c.buried_until),
                    Val::int(c.flags),
                    Val::text(&c.sched_state),
                    Val::int(c.learning_step),
                ],
            )
            .await?;
        if affected == 0 {
            stats.skipped_cards += 1;
            continue;
        }
        card_ids.insert(new_card_id.clone());
        card_map.insert(c.id.clone(), new_card_id);
        stats.cards += 1;
    }

    // ---- review history --------------------------------------------------------
    if opts.history {
        for r in &col.reviews {
            let Some(card_id) = card_map.get(&r.card_id) else {
                stats.skipped_reviews += 1;
                continue;
            };
            let affected = tx
                .exec(
                    "INSERT INTO review_log (id, card_id, reviewed_at, rating, state_before, due_before, \
                     stability_before, difficulty_before, last_review_before, reps_before, lapses_before, \
                     step_before, elapsed_ms, interval_after, buried_sibling_ids) \
                     VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT (id) DO NOTHING",
                    &[
                        Val::text(&r.id),
                        Val::text(card_id),
                        Val::Int(r.reviewed_at),
                        Val::Int(r.rating),
                        Val::text(&r.state_before),
                        Val::Int(r.due_before),
                        Val::Real(r.stability_before),
                        Val::Real(r.difficulty_before),
                        Val::OptInt(r.last_review_before),
                        Val::Int(r.reps_before),
                        Val::Int(r.lapses_before),
                        Val::Int(r.step_before),
                        Val::Int(r.elapsed_ms),
                        Val::Int(r.interval_after),
                        Val::Json(serde_json::to_string(
                            &r.buried_sibling_ids
                                .iter()
                                .map(|id| card_map.get(id).cloned().unwrap_or_else(|| id.clone()))
                                .collect::<Vec<_>>(),
                        )?),
                    ],
                )
                .await?;
            if affected == 0 {
                stats.skipped_reviews += 1;
            } else {
                stats.reviews += 1;
            }
        }
    }
    Ok(stats)
}

/// Pretty-print helper for presets used by importers.
pub fn default_preset_id() -> &'static str {
    DEFAULT_PRESET_ID
}
