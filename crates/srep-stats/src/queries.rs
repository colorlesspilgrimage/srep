//! SQL loaders (SQLite + Postgres) feeding the pure metrics.

use crate::metrics::{CardDueRow, ReviewStatRow};
use anyhow::Result;
use sqlx::Row;
use srep_db::DbPool;

#[derive(Debug, Default, Clone)]
pub struct ReviewFilter {
    /// Inclusive lower bound on `reviewed_at` (ms).
    pub since_ms: Option<i64>,
    /// Exclusive upper bound on `reviewed_at` (ms).
    pub until_ms: Option<i64>,
    /// Only reviews of cards whose deck uses this preset.
    pub preset_id: Option<String>,
}

enum Arg {
    I64(i64),
    Text(String),
}

fn review_sql(pg: bool, filter: &ReviewFilter, ordered: bool) -> (String, Vec<Arg>) {
    let mut sql = String::from(
        "SELECT r.reviewed_at AS reviewed_at, CAST(r.rating AS BIGINT) AS rating, \
         r.state_before AS state_before, CAST(r.elapsed_ms AS BIGINT) AS elapsed_ms, \
         r.card_id AS card_id, d.preset_id AS preset_id \
         FROM review_log r \
         INNER JOIN card c ON c.id = r.card_id \
         INNER JOIN note n ON n.id = c.note_id AND n.deleted_at IS NULL \
         LEFT JOIN deck d ON d.id = c.deck_id",
    );
    let mut args = Vec::new();
    let mut clauses = Vec::new();
    let ph = |args: &mut Vec<Arg>, arg: Arg| {
        args.push(arg);
        if pg {
            format!("${}", args.len())
        } else {
            "?".to_string()
        }
    };
    if let Some(since) = filter.since_ms {
        let p = ph(&mut args, Arg::I64(since));
        clauses.push(format!("r.reviewed_at >= {p}"));
    }
    if let Some(until) = filter.until_ms {
        let p = ph(&mut args, Arg::I64(until));
        clauses.push(format!("r.reviewed_at < {p}"));
    }
    if let Some(preset) = &filter.preset_id {
        let p = ph(&mut args, Arg::Text(preset.clone()));
        clauses.push(format!("d.preset_id = {p}"));
    }
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    if ordered {
        sql.push_str(" ORDER BY r.card_id, r.reviewed_at, r.id");
    }
    (sql, args)
}

macro_rules! review_row {
    ($r:expr) => {
        ReviewStatRow {
            reviewed_at: $r.try_get("reviewed_at")?,
            rating: $r.try_get::<i64, _>("rating")? as i32,
            state_before: $r.try_get("state_before")?,
            elapsed_ms: $r.try_get("elapsed_ms")?,
            card_id: $r.try_get("card_id")?,
            preset_id: $r.try_get("preset_id")?,
        }
    };
}

/// Reviews of live (non-trashed) notes. `ordered` sorts by card then time,
/// which the optimizer needs to rebuild per-card histories.
pub async fn review_rows(
    pool: &DbPool,
    filter: &ReviewFilter,
    ordered: bool,
) -> Result<Vec<ReviewStatRow>> {
    let (sql, args) = review_sql(matches!(pool, DbPool::Postgres(_)), filter, ordered);
    let mut out = Vec::new();
    match pool {
        DbPool::Sqlite(p) => {
            let mut q = sqlx::query(&sql);
            for a in args {
                q = match a {
                    Arg::I64(v) => q.bind(v),
                    Arg::Text(v) => q.bind(v),
                };
            }
            for r in q.fetch_all(p).await? {
                out.push(review_row!(r));
            }
        }
        DbPool::Postgres(p) => {
            let mut q = sqlx::query(&sql);
            for a in args {
                q = match a {
                    Arg::I64(v) => q.bind(v),
                    Arg::Text(v) => q.bind(v),
                };
            }
            for r in q.fetch_all(p).await? {
                out.push(review_row!(r));
            }
        }
    }
    Ok(out)
}

const CARD_DUE_SQL: &str = "SELECT c.due AS due, c.sched_state AS sched_state, c.state AS state, \
     c.stability AS stability, c.last_review AS last_review \
     FROM card c INNER JOIN note n ON n.id = c.note_id AND n.deleted_at IS NULL";

macro_rules! card_row {
    ($r:expr) => {
        CardDueRow {
            due: $r.try_get("due")?,
            sched_state: $r.try_get("sched_state")?,
            state: $r.try_get("state")?,
            stability: $r.try_get("stability")?,
            last_review: $r.try_get("last_review")?,
        }
    };
}

pub async fn card_due_rows(pool: &DbPool) -> Result<Vec<CardDueRow>> {
    let mut out = Vec::new();
    match pool {
        DbPool::Sqlite(p) => {
            for r in sqlx::query(CARD_DUE_SQL).fetch_all(p).await? {
                out.push(card_row!(r));
            }
        }
        DbPool::Postgres(p) => {
            for r in sqlx::query(CARD_DUE_SQL).fetch_all(p).await? {
                out.push(card_row!(r));
            }
        }
    }
    Ok(out)
}

/// Number of review-log rows belonging to cards in decks using `preset_id`.
pub async fn count_preset_reviews(pool: &DbPool, preset_id: &str) -> Result<usize> {
    let n: i64 = match pool {
        DbPool::Sqlite(p) => {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM review_log r \
                 INNER JOIN card c ON c.id = r.card_id \
                 INNER JOIN note n ON n.id = c.note_id AND n.deleted_at IS NULL \
                 INNER JOIN deck d ON d.id = c.deck_id WHERE d.preset_id = ?",
            )
            .bind(preset_id)
            .fetch_one(p)
            .await?
        }
        DbPool::Postgres(p) => {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM review_log r \
                 INNER JOIN card c ON c.id = r.card_id \
                 INNER JOIN note n ON n.id = c.note_id AND n.deleted_at IS NULL \
                 INNER JOIN deck d ON d.id = c.deck_id WHERE d.preset_id = $1",
            )
            .bind(preset_id)
            .fetch_one(p)
            .await?
        }
    };
    Ok(n.max(0) as usize)
}
