//! Anki `.apkg` exporter (legacy schema 11 collection, uncompressed media).
//!
//! The archive follows the long-standing `collection.anki2` layout that every
//! Anki version can import. It carries decks, note types, notes, tags, cards
//! with converted scheduling, review history and referenced media.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use srep_domain::types::NoteTypeWithTemplates;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use crate::collection::{referenced_media, Collection};

const DAY_MS: i64 = 86_400_000;

fn media_path(dir: &Path, sha: &str) -> std::path::PathBuf {
    dir.join(&sha[..2]).join(sha)
}

fn is_cloze(nt: &NoteTypeWithTemplates) -> bool {
    nt.templates
        .iter()
        .any(|t| t.front_tpl.contains("{{cloze:"))
}

/// Anki stores a 32-bit checksum of the first field. We derive ours from SHA-256;
/// Anki only uses it for duplicate hints and recomputes it on "Check Database".
fn csum(text: &str) -> i64 {
    let d = Sha256::digest(text.as_bytes());
    i64::from(u32::from_be_bytes([d[0], d[1], d[2], d[3]]))
}

pub struct Exported {
    pub file: tempfile::NamedTempFile,
    pub missing_media: Vec<String>,
}

pub async fn export(col: &Collection, media_dir: &Path, now_ms: i64) -> Result<Exported> {
    let live: Vec<_> = col
        .notes
        .iter()
        .filter(|n| n.note.deleted_at.is_none())
        .collect();
    let earliest = live
        .iter()
        .map(|n| n.note.created_at)
        .min()
        .unwrap_or(now_ms);
    let crt = (earliest / 1000).max(0) / 86_400 * 86_400;
    let mut next_id = now_ms;
    let mut take_id = || {
        next_id += 1;
        next_id
    };

    // ---- ids ---------------------------------------------------------------------------
    let mut preset_ids: HashMap<&str, i64> = HashMap::new();
    for (i, p) in col.presets.iter().enumerate() {
        preset_ids.insert(p.id.as_str(), i as i64 + 1);
    }
    let mut deck_ids: HashMap<&str, i64> = HashMap::new();
    for d in &col.decks {
        deck_ids.insert(d.id.as_str(), take_id());
    }
    let mut model_ids: HashMap<&str, i64> = HashMap::new();
    for t in &col.note_types {
        model_ids.insert(t.id.as_str(), take_id());
    }
    let types: HashMap<&str, &NoteTypeWithTemplates> =
        col.note_types.iter().map(|t| (t.id.as_str(), t)).collect();
    let tpl_ord: HashMap<&str, i64> = col
        .note_types
        .iter()
        .flat_map(|t| {
            t.templates
                .iter()
                .map(|x| (x.id.as_str(), i64::from(x.ordinal)))
        })
        .collect();

    // ---- media names ---------------------------------------------------------------------
    let wanted = referenced_media(&live.iter().map(|n| (*n).clone()).collect::<Vec<_>>());
    let mut media_name: HashMap<String, String> = HashMap::new();
    let mut used_names: HashSet<String> = HashSet::new();
    let mut missing: Vec<String> = Vec::new();
    let mut media_files: Vec<(String, std::path::PathBuf)> = Vec::new();
    for m in &col.media {
        if !wanted.contains(&m.sha256) {
            continue;
        }
        let path = media_path(media_dir, &m.sha256);
        if !path.exists() {
            missing.push(m.sha256.clone());
            continue;
        }
        let mut name = crate::anki_read::basename(&m.original_name);
        if !name.contains('.') {
            name = format!("{name}.{}", crate::mime::extension(&m.mime));
        }
        if !used_names.insert(name.clone()) {
            name = format!("{}_{name}", &m.sha256[..8]);
            used_names.insert(name.clone());
        }
        media_name.insert(m.sha256.clone(), name.clone());
        media_files.push((name, path));
    }
    let rewrite = |text: &str| -> String {
        let mut out = text.to_string();
        for (sha, name) in &media_name {
            out = out.replace(&format!("{{{{media:{sha}}}}}"), name);
        }
        out
    };

    // ---- collection json -------------------------------------------------------------------
    let mut models = serde_json::Map::new();
    for t in &col.note_types {
        let id = model_ids[t.id.as_str()];
        let mut tpls: Vec<_> = t.templates.iter().collect();
        tpls.sort_by_key(|x| x.ordinal);
        models.insert(
            id.to_string(),
            json!({
                "id": id, "name": t.name, "type": i32::from(is_cloze(t)), "mod": now_ms / 1000,
                "usn": -1, "sortf": t.sort_field_idx, "did": Value::Null, "tags": [], "vers": [],
                "css": ".card { font-family: arial; font-size: 20px; text-align: center; }",
                "latexPre": "", "latexPost": "", "latexsvg": false,
                "req": tpls.iter().map(|x| json!([x.ordinal, "any", [0]])).collect::<Vec<_>>(),
                "flds": t.fields.iter().enumerate().map(|(i, f)| json!({
                    "name": f, "ord": i, "sticky": false, "rtl": false,
                    "font": "Arial", "size": 20, "media": []
                })).collect::<Vec<_>>(),
                "tmpls": tpls.iter().map(|x| json!({
                    "name": x.name, "ord": x.ordinal, "qfmt": x.front_tpl, "afmt": x.back_tpl,
                    "bqfmt": "", "bafmt": "", "did": Value::Null, "bfont": "", "bsize": 0
                })).collect::<Vec<_>>(),
            }),
        );
    }
    let mut decks = serde_json::Map::new();
    let deck_json = |id: i64, name: &str, conf: i64| {
        json!({
            "id": id, "name": name, "mod": now_ms / 1000, "usn": -1, "lrnToday": [0, 0],
            "revToday": [0, 0], "newToday": [0, 0], "timeToday": [0, 0], "collapsed": false,
            "browserCollapsed": false, "desc": "", "dyn": 0, "conf": conf,
            "extendNew": 0, "extendRev": 0
        })
    };
    decks.insert("1".into(), deck_json(1, "Default", 1));
    for d in &col.decks {
        let id = deck_ids[d.id.as_str()];
        let conf = preset_ids.get(d.preset_id.as_str()).copied().unwrap_or(1);
        decks.insert(id.to_string(), deck_json(id, &d.path, conf));
    }
    let mut dconf = serde_json::Map::new();
    let conf_json = |id: i64,
                     name: &str,
                     new_per_day: i32,
                     rev_per_day: i32,
                     max_ivl: i32,
                     learn: &[i32],
                     relearn: &[i32],
                     bury: bool,
                     order: &str| {
        json!({
            "id": id, "name": name, "mod": now_ms / 1000, "usn": -1, "maxTaken": 60,
            "autoplay": true, "timer": 0, "replayq": true,
            "new": { "bury": bury, "delays": learn, "initialFactor": 2500, "ints": [1, 4, 0],
                     "order": if order == "random" { 0 } else { 1 }, "perDay": new_per_day },
            "rev": { "bury": bury, "ease4": 1.3, "ivlFct": 1, "maxIvl": max_ivl,
                     "perDay": rev_per_day, "hardFactor": 1.2 },
            "lapse": { "delays": relearn, "leechAction": 1, "leechFails": 8, "minInt": 1, "mult": 0 }
        })
    };
    dconf.insert(
        "1".into(),
        conf_json(
            1,
            "Default",
            20,
            200,
            36_500,
            &[1, 10],
            &[10],
            false,
            "added",
        ),
    );
    for p in &col.presets {
        let id = preset_ids[p.id.as_str()];
        dconf.insert(
            id.to_string(),
            conf_json(
                id,
                &p.name,
                p.new_per_day,
                p.reviews_per_day,
                p.max_interval,
                &p.learning_steps,
                &p.relearning_steps,
                p.bury_siblings,
                &p.new_order,
            ),
        );
    }

    // ---- sqlite file --------------------------------------------------------------------------
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("collection.anki2");
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    for ddl in [
        "CREATE TABLE col (id integer primary key, crt integer not null, mod integer not null, scm integer not null, ver integer not null, dty integer not null, usn integer not null, ls integer not null, conf text not null, models text not null, decks text not null, dconf text not null, tags text not null)",
        "CREATE TABLE notes (id integer primary key, guid text not null, mid integer not null, mod integer not null, usn integer not null, tags text not null, flds text not null, sfld integer not null, csum integer not null, flags integer not null, data text not null)",
        "CREATE TABLE cards (id integer primary key, nid integer not null, did integer not null, ord integer not null, mod integer not null, usn integer not null, type integer not null, queue integer not null, due integer not null, ivl integer not null, factor integer not null, reps integer not null, lapses integer not null, left integer not null, odue integer not null, odid integer not null, flags integer not null, data text not null)",
        "CREATE TABLE revlog (id integer primary key, cid integer not null, usn integer not null, ease integer not null, ivl integer not null, lastIvl integer not null, factor integer not null, time integer not null, type integer not null)",
        "CREATE TABLE graves (usn integer not null, oid integer not null, type integer not null)",
        "CREATE INDEX ix_notes_usn on notes (usn)",
        "CREATE INDEX ix_cards_nid on cards (nid)",
        "CREATE INDEX ix_cards_sched on cards (did, queue, due)",
        "CREATE INDEX ix_revlog_cid on revlog (cid)",
    ] {
        sqlx::query(ddl).execute(&pool).await?;
    }
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO col VALUES (1,?,?,?,11,0,0,0,'{}',?,?,?,'{}')")
        .bind(crt)
        .bind(now_ms)
        .bind(now_ms)
        .bind(Value::Object(models).to_string())
        .bind(Value::Object(decks).to_string())
        .bind(Value::Object(dconf).to_string())
        .execute(&mut *tx)
        .await?;

    let mut note_ids: HashMap<&str, i64> = HashMap::new();
    for n in &live {
        let nt = types.get(n.note.note_type_id.as_str());
        let id = take_id();
        note_ids.insert(n.note.id.as_str(), id);
        let fields: Vec<String> = n.note.fields.iter().map(|f| rewrite(f)).collect();
        let sort_idx = nt.map(|t| t.sort_field_idx as usize).unwrap_or(0);
        let sfld = fields.get(sort_idx).cloned().unwrap_or_default();
        let tags = if n.tags.is_empty() {
            String::new()
        } else {
            format!(" {} ", n.tags.join(" "))
        };
        sqlx::query("INSERT INTO notes VALUES (?,?,?,?,-1,?,?,?,?,0,'')")
            .bind(id)
            .bind(&n.note.guid)
            .bind(
                model_ids
                    .get(n.note.note_type_id.as_str())
                    .copied()
                    .unwrap_or(0),
            )
            .bind(n.note.updated_at / 1000)
            .bind(tags)
            .bind(fields.join("\u{1f}"))
            .bind(&sfld)
            .bind(csum(&sfld))
            .execute(&mut *tx)
            .await?;
    }
    let mut card_ids: HashMap<&str, i64> = HashMap::new();
    for c in &col.cards {
        let Some(nid) = note_ids.get(c.note_id.as_str()) else {
            continue;
        };
        let id = take_id();
        card_ids.insert(c.id.as_str(), id);
        let did = c
            .deck_id
            .as_deref()
            .and_then(|d| deck_ids.get(d).copied())
            .unwrap_or(1);
        let is_cloze_card = c.ordinal > 0
            || col.note_types.iter().any(|t| {
                t.templates
                    .iter()
                    .any(|x| x.id == c.template_id && x.front_tpl.contains("{{cloze:"))
            });
        let ord = if is_cloze_card {
            i64::from(c.ordinal)
        } else {
            tpl_ord.get(c.template_id.as_str()).copied().unwrap_or(0)
        };
        let (ctype, mut queue, due, ivl, factor, left) = match c.sched_state.as_str() {
            "learning" | "relearning" => (
                if c.sched_state == "learning" { 1 } else { 3 },
                1,
                c.due / 1000,
                0,
                2500,
                1001,
            ),
            "review" => {
                let day = ((c.due / 1000 - crt) / 86_400).max(0);
                let f = (2500.0 + (5.0 - c.difficulty) * 300.0).clamp(1300.0, 3500.0) as i64;
                (2, 2, day, (c.stability.round() as i64).max(1), f, 0)
            }
            _ => (0, 0, i64::from(c.position), 0, 0, 0),
        };
        if c.state == "suspended" {
            queue = -1;
        } else if c.state == "buried" {
            queue = -2;
        }
        sqlx::query("INSERT INTO cards VALUES (?,?,?,?,?,-1,?,?,?,?,?,?,?,?,0,0,?,'')")
            .bind(id)
            .bind(nid)
            .bind(did)
            .bind(ord)
            .bind(now_ms / 1000)
            .bind(ctype)
            .bind(queue)
            .bind(due)
            .bind(ivl)
            .bind(factor)
            .bind(c.reps)
            .bind(c.lapses)
            .bind(left)
            .bind(i64::from(c.flags & 7))
            .execute(&mut *tx)
            .await?;
    }
    let mut used_rev: HashSet<i64> = HashSet::new();
    for r in &col.reviews {
        let Some(cid) = card_ids.get(r.card_id.as_str()) else {
            continue;
        };
        let mut id = r.reviewed_at;
        while !used_rev.insert(id) {
            id += 1;
        }
        let ivl = if r.interval_after >= 1440 {
            r.interval_after / 1440
        } else {
            -(r.interval_after * 60)
        };
        let kind = match r.state_before.as_str() {
            "review" => 1,
            "relearning" => 2,
            _ => 0,
        };
        sqlx::query("INSERT INTO revlog VALUES (?,?,-1,?,?,0,2500,?,?)")
            .bind(id)
            .bind(cid)
            .bind(r.rating)
            .bind(ivl)
            .bind(r.elapsed_ms)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    pool.close().await;

    // ---- zip ------------------------------------------------------------------------------------
    let out = tempfile::NamedTempFile::new()?;
    let out_path = out.path().to_path_buf();
    let db_path2 = db_path.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = std::fs::OpenOptions::new().write(true).open(&out_path)?;
        let mut zip = ZipWriter::new(file);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let deflated =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("collection.anki2", deflated)?;
        let mut db = std::fs::File::open(&db_path2)?;
        std::io::copy(&mut db, &mut zip)?;
        let mut map = serde_json::Map::new();
        for (i, (name, path)) in media_files.iter().enumerate() {
            map.insert(i.to_string(), Value::String(name.clone()));
            zip.start_file(i.to_string(), stored)?;
            let mut f = std::fs::File::open(path)?;
            std::io::copy(&mut f, &mut zip)?;
        }
        zip.start_file("media", deflated)?;
        zip.write_all(Value::Object(map).to_string().as_bytes())?;
        zip.finish()?;
        Ok(())
    })
    .await??;
    drop(dir);
    let _ = DAY_MS;
    Ok(Exported {
        file: out,
        missing_media: missing,
    })
}
