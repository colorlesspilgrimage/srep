use crate::query::{parse_query, BrowseQuery, Is};
use anyhow::Result;
use serde::Serialize;
use sqlx::Row;
use srep_db::DbPool;
use srep_study::day_clock::study_window;
use srep_study::store::StudyStore;
use srep_study::study_settings::get_settings_default;
use std::collections::HashMap;

const FRONT_LIMIT: usize = 80;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowseRow {
    pub card_id: String,
    pub note_id: String,
    pub deck_id: String,
    pub deck_path: String,
    pub state: String,
    pub due: i64,
    pub lapses: i32,
    /// First field with markup stripped and truncated: safe to show as text.
    pub front_text: String,
    pub fields: Vec<String>,
    pub tags: Vec<String>,
}

pub struct BrowsePage {
    pub rows: Vec<BrowseRow>,
    pub next_cursor: Option<String>,
}

enum Arg {
    I64(i64),
    Text(String),
}

/// Collects bind values and hands out dialect-correct placeholders.
struct Binds {
    pg: bool,
    args: Vec<Arg>,
}

impl Binds {
    fn push(&mut self, arg: Arg) -> String {
        self.args.push(arg);
        if self.pg {
            format!("${}", self.args.len())
        } else {
            "?".to_string()
        }
    }
}

pub fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn ascii_lower(value: &str) -> String {
    value.to_ascii_lowercase()
}

/// Removes `<...>` markup and collapses whitespace; truncates to 80 chars.
pub fn front_text(fields: &[String]) -> String {
    let raw = fields.first().map(String::as_str).unwrap_or("");
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        match rest[open..].find('>') {
            // A tag: drop it. An unmatched '<' is just text.
            Some(close) => rest = &rest[open + close + 1..],
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(FRONT_LIMIT).collect()
}

fn build_where(
    query: &BrowseQuery,
    window_end_ms: i64,
    cursor: Option<&str>,
    binds: &mut Binds,
) -> String {
    let pg = binds.pg;
    let mut parts: Vec<String> = vec![
        "note.deleted_at IS NULL".into(),
        "deck.archived_at IS NULL".into(),
    ];
    if let Some(c) = cursor {
        let p = binds.push(Arg::Text(c.to_string()));
        parts.push(format!("card.id > {p}"));
    }
    for path in &query.decks {
        // The deck itself or anything under it ("path::...").
        let eq = binds.push(Arg::Text(path.clone()));
        let len = binds.push(Arg::I64(path.chars().count() as i64 + 2));
        let prefix = binds.push(Arg::Text(format!("{path}::")));
        parts.push(format!(
            "(deck.path = {eq} OR substr(deck.path, 1, CAST({len} AS INTEGER)) = {prefix})"
        ));
    }
    for tag in &query.tags {
        let p = binds.push(Arg::Text(tag.clone()));
        parts.push(format!(
            "EXISTS (SELECT 1 FROM note_tag WHERE note_tag.note_id = card.note_id \
             AND lower(note_tag.tag) = {p})"
        ));
    }
    for flag in &query.is {
        parts.push(match flag {
            Is::New => "card.state = 'new'".into(),
            Is::Suspended => "card.state = 'suspended'".into(),
            Is::Due => {
                let p = binds.push(Arg::I64(window_end_ms));
                format!("(card.state = 'review' AND card.due < {p})")
            }
        });
    }
    for prop in &query.props {
        let p = binds.push(Arg::I64(prop.value));
        parts.push(format!("card.lapses {} {p}", prop.op.sql()));
    }
    for text in &query.texts {
        let p = binds.push(Arg::Text(format!("%{}%", escape_like(&ascii_lower(text)))));
        parts.push(if pg {
            format!(
                "EXISTS (SELECT 1 FROM jsonb_array_elements_text(note.fields) AS field(value) \
                 WHERE translate(field.value, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', \
                 'abcdefghijklmnopqrstuvwxyz') LIKE {p} ESCAPE '\\')"
            )
        } else {
            format!(
                "EXISTS (SELECT 1 FROM json_each(note.fields) AS field \
                 WHERE lower(field.value) LIKE {p} ESCAPE '\\')"
            )
        });
    }
    parts.join(" AND ")
}

const SELECT: &str = "SELECT card.id AS card_id, note.id AS note_id, deck.id AS deck_id, \
     deck.path AS deck_path, card.state AS state, card.due AS due, \
     CAST(card.lapses AS BIGINT) AS lapses, note.fields AS fields \
     FROM card \
     INNER JOIN note ON note.id = card.note_id \
     INNER JOIN deck ON deck.id = card.deck_id";

struct RawRow {
    card_id: String,
    note_id: String,
    deck_id: String,
    deck_path: String,
    state: String,
    due: i64,
    lapses: i64,
    fields: Vec<String>,
}

macro_rules! raw_row {
    ($r:expr, $fields:expr) => {
        RawRow {
            card_id: $r.try_get("card_id")?,
            note_id: $r.try_get("note_id")?,
            deck_id: $r.try_get("deck_id")?,
            deck_path: $r.try_get("deck_path")?,
            state: $r.try_get("state")?,
            due: $r.try_get("due")?,
            lapses: $r.try_get("lapses")?,
            fields: $fields,
        }
    };
}

pub async fn search_browse(
    pool: &DbPool,
    q: Option<&str>,
    limit: usize,
    cursor: Option<&str>,
) -> Result<Result<BrowsePage, &'static str>> {
    let limit = limit.clamp(1, 100);
    let Ok(parsed) = parse_query(q.unwrap_or("")) else {
        return Ok(Err("bad_query"));
    };
    if let Some(c) = cursor {
        if uuid::Uuid::parse_str(c).is_err() {
            return Ok(Err("bad_query"));
        }
    }
    let study = StudyStore::new(pool);
    let raw = study.get_study_settings().await?;
    let settings = match get_settings_default(raw.as_ref()) {
        Ok(s) => s,
        Err(_) => return Ok(Err("bad_query")),
    };
    let window_end = study_window(chrono::Utc::now().timestamp_millis(), &settings).end_ms;

    let mut binds = Binds {
        pg: matches!(pool, DbPool::Postgres(_)),
        args: Vec::new(),
    };
    let where_sql = build_where(&parsed, window_end, cursor, &mut binds);
    let limit_ph = binds.push(Arg::I64(limit as i64 + 1));
    let sql = format!("{SELECT} WHERE {where_sql} ORDER BY card.id LIMIT {limit_ph}");

    let mut rows: Vec<RawRow> = Vec::new();
    match pool {
        DbPool::Sqlite(p) => {
            let mut query = sqlx::query(&sql);
            for a in binds.args {
                query = match a {
                    Arg::I64(v) => query.bind(v),
                    Arg::Text(v) => query.bind(v),
                };
            }
            for r in query.fetch_all(p).await? {
                let json: String = r.try_get("fields")?;
                let fields = serde_json::from_str(&json).unwrap_or_default();
                rows.push(raw_row!(r, fields));
            }
        }
        DbPool::Postgres(p) => {
            let mut query = sqlx::query(&sql);
            for a in binds.args {
                query = match a {
                    Arg::I64(v) => query.bind(v),
                    Arg::Text(v) => query.bind(v),
                };
            }
            for r in query.fetch_all(p).await? {
                let json: serde_json::Value = r.try_get("fields")?;
                let fields = serde_json::from_value(json).unwrap_or_default();
                rows.push(raw_row!(r, fields));
            }
        }
    }

    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let note_ids: Vec<String> = rows.iter().map(|r| r.note_id.clone()).collect();
    let tags = load_tags(pool, &note_ids).await?;
    let next_cursor = has_more
        .then(|| rows.last().map(|r| r.card_id.clone()))
        .flatten();
    let rows = rows
        .into_iter()
        .map(|r| BrowseRow {
            front_text: front_text(&r.fields),
            // A note's cards share its tags, so clone rather than take them.
            tags: tags.get(&r.note_id).cloned().unwrap_or_default(),
            card_id: r.card_id,
            note_id: r.note_id,
            deck_id: r.deck_id,
            deck_path: r.deck_path,
            state: r.state,
            due: r.due,
            lapses: r.lapses as i32,
            fields: r.fields,
        })
        .collect();
    Ok(Ok(BrowsePage { rows, next_cursor }))
}

/// Tags for a page of notes in one query (notes can repeat across cards).
async fn load_tags(pool: &DbPool, note_ids: &[String]) -> Result<HashMap<String, Vec<String>>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    if note_ids.is_empty() {
        return Ok(map);
    }
    let mut unique: Vec<&String> = note_ids.iter().collect();
    unique.sort();
    unique.dedup();
    let pairs: Vec<(String, String)> = match pool {
        DbPool::Sqlite(p) => {
            let ph = vec!["?"; unique.len()].join(",");
            let sql = format!(
                "SELECT note_id, tag FROM note_tag WHERE note_id IN ({ph}) ORDER BY note_id, tag"
            );
            let mut q = sqlx::query(&sql);
            for id in &unique {
                q = q.bind(id.as_str());
            }
            let mut out = Vec::new();
            for r in q.fetch_all(p).await? {
                out.push((r.try_get("note_id")?, r.try_get("tag")?));
            }
            out
        }
        DbPool::Postgres(p) => {
            let ph = (1..=unique.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT note_id, tag FROM note_tag WHERE note_id IN ({ph}) ORDER BY note_id, tag"
            );
            let mut q = sqlx::query(&sql);
            for id in &unique {
                q = q.bind(id.as_str());
            }
            let mut out = Vec::new();
            for r in q.fetch_all(p).await? {
                out.push((r.try_get("note_id")?, r.try_get("tag")?));
            }
            out
        }
    };
    for (note, tag) in pairs {
        map.entry(note).or_default().push(tag);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_text_strips_markup_and_truncates() {
        let f = |s: &str| front_text(&[s.to_string()]);
        assert_eq!(f("<b>bold</b>  and\n text"), "bold and text");
        assert_eq!(f("<script>alert(1)</script>x"), "alert(1)x");
        assert_eq!(f("a < b"), "a < b");
        assert_eq!(f(&"é".repeat(200)).chars().count(), FRONT_LIMIT);
        assert_eq!(front_text(&[]), "");
    }

    #[test]
    fn escape_like_escapes_wildcards() {
        assert_eq!(escape_like(r"50%_off\"), r"50\%\_off\\");
    }

    #[test]
    fn where_clause_binds_in_order_for_both_dialects() {
        let q = parse_query("deck:A tag:x is:due prop:lapses>2 hi").unwrap();
        let mut sqlite = Binds {
            pg: false,
            args: vec![],
        };
        let s = build_where(&q, 99, Some("cur"), &mut sqlite);
        assert!(!s.contains('$'));
        assert_eq!(sqlite.args.len(), s.matches('?').count());
        let mut pg = Binds {
            pg: true,
            args: vec![],
        };
        let s = build_where(&q, 99, Some("cur"), &mut pg);
        assert!(s.contains("jsonb_array_elements_text"));
        assert!(s.contains(&format!("${}", pg.args.len())));
    }
}
