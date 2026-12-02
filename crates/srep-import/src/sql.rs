//! Tiny dual-dialect SQL helper (SQLite / Postgres) for import and export.
//!
//! Statements are written once with `?` placeholders. On Postgres each `?`
//! is rewritten to `$n` with an explicit cast chosen from the bound value, so
//! `i64` values bind cleanly into both `integer` and `bigint` columns and JSON
//! text lands in `jsonb` columns.

use anyhow::{anyhow, Result};
use sqlx::postgres::PgRow;
use sqlx::sqlite::SqliteRow;
use sqlx::{Postgres, Row, Sqlite, Transaction};
use srep_db::DbPool;

#[derive(Debug, Clone)]
pub enum Val {
    Text(String),
    OptText(Option<String>),
    Int(i64),
    OptInt(Option<i64>),
    Real(f64),
    Bool(bool),
    /// JSON text: plain text on SQLite, `::jsonb` on Postgres.
    Json(String),
}

impl Val {
    pub fn text(s: impl Into<String>) -> Self {
        Val::Text(s.into())
    }
    pub fn int(v: impl Into<i64>) -> Self {
        Val::Int(v.into())
    }
}

pub enum AnyTx {
    Sqlite(Transaction<'static, Sqlite>),
    Pg(Transaction<'static, Postgres>),
}

pub enum AnyRow {
    Sqlite(SqliteRow),
    Pg(PgRow),
}

fn pg_sql(sql: &str, vals: &[Val]) -> String {
    let mut out = String::with_capacity(sql.len() + vals.len() * 12);
    let mut n = 0usize;
    for ch in sql.chars() {
        if ch == '?' {
            let cast = match vals.get(n) {
                Some(Val::Int(_)) | Some(Val::OptInt(_)) => "::bigint",
                Some(Val::Real(_)) => "::double precision",
                Some(Val::Json(_)) => "::jsonb",
                Some(Val::Text(_)) | Some(Val::OptText(_)) | Some(Val::Bool(_)) | None => "",
            };
            n += 1;
            out.push('$');
            out.push_str(&n.to_string());
            out.push_str(cast);
        } else {
            out.push(ch);
        }
    }
    out
}

impl AnyTx {
    pub async fn begin(pool: &DbPool, read_only: bool) -> Result<AnyTx> {
        match pool {
            DbPool::Sqlite(p) => Ok(AnyTx::Sqlite(p.begin().await?)),
            DbPool::Postgres(p) => {
                let mut tx = p.begin().await?;
                if read_only {
                    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                        .execute(&mut *tx)
                        .await?;
                }
                Ok(AnyTx::Pg(tx))
            }
        }
    }

    pub async fn commit(self) -> Result<()> {
        match self {
            AnyTx::Sqlite(t) => t.commit().await?,
            AnyTx::Pg(t) => t.commit().await?,
        }
        Ok(())
    }

    pub async fn rollback(self) -> Result<()> {
        match self {
            AnyTx::Sqlite(t) => t.rollback().await?,
            AnyTx::Pg(t) => t.rollback().await?,
        }
        Ok(())
    }

    pub async fn exec(&mut self, sql: &str, vals: &[Val]) -> Result<u64> {
        match self {
            AnyTx::Sqlite(tx) => {
                let mut q = sqlx::query(sql);
                for v in vals {
                    q = match v {
                        Val::Text(s) | Val::Json(s) => q.bind(s.clone()),
                        Val::OptText(s) => q.bind(s.clone()),
                        Val::Int(i) => q.bind(*i),
                        Val::OptInt(i) => q.bind(*i),
                        Val::Real(f) => q.bind(*f),
                        Val::Bool(b) => q.bind(*b),
                    };
                }
                Ok(q.execute(&mut **tx).await?.rows_affected())
            }
            AnyTx::Pg(tx) => {
                let sql = pg_sql(sql, vals);
                let mut q = sqlx::query(&sql);
                for v in vals {
                    q = match v {
                        Val::Text(s) | Val::Json(s) => q.bind(s.clone()),
                        Val::OptText(s) => q.bind(s.clone()),
                        Val::Int(i) => q.bind(*i),
                        Val::OptInt(i) => q.bind(*i),
                        Val::Real(f) => q.bind(*f),
                        Val::Bool(b) => q.bind(*b),
                    };
                }
                Ok(q.execute(&mut **tx).await?.rows_affected())
            }
        }
    }

    pub async fn fetch(&mut self, sql: &str, vals: &[Val]) -> Result<Vec<AnyRow>> {
        match self {
            AnyTx::Sqlite(tx) => {
                let mut q = sqlx::query(sql);
                for v in vals {
                    q = match v {
                        Val::Text(s) | Val::Json(s) => q.bind(s.clone()),
                        Val::OptText(s) => q.bind(s.clone()),
                        Val::Int(i) => q.bind(*i),
                        Val::OptInt(i) => q.bind(*i),
                        Val::Real(f) => q.bind(*f),
                        Val::Bool(b) => q.bind(*b),
                    };
                }
                Ok(q.fetch_all(&mut **tx)
                    .await?
                    .into_iter()
                    .map(AnyRow::Sqlite)
                    .collect())
            }
            AnyTx::Pg(tx) => {
                let sql = pg_sql(sql, vals);
                let mut q = sqlx::query(&sql);
                for v in vals {
                    q = match v {
                        Val::Text(s) | Val::Json(s) => q.bind(s.clone()),
                        Val::OptText(s) => q.bind(s.clone()),
                        Val::Int(i) => q.bind(*i),
                        Val::OptInt(i) => q.bind(*i),
                        Val::Real(f) => q.bind(*f),
                        Val::Bool(b) => q.bind(*b),
                    };
                }
                Ok(q.fetch_all(&mut **tx)
                    .await?
                    .into_iter()
                    .map(AnyRow::Pg)
                    .collect())
            }
        }
    }
}

impl AnyRow {
    pub fn s(&self, col: &str) -> Result<String> {
        Ok(match self {
            AnyRow::Sqlite(r) => r.try_get::<String, _>(col)?,
            AnyRow::Pg(r) => r.try_get::<String, _>(col)?,
        })
    }

    pub fn os(&self, col: &str) -> Result<Option<String>> {
        Ok(match self {
            AnyRow::Sqlite(r) => r.try_get::<Option<String>, _>(col)?,
            AnyRow::Pg(r) => r.try_get::<Option<String>, _>(col)?,
        })
    }

    pub fn i(&self, col: &str) -> Result<i64> {
        self.oi(col)?.ok_or_else(|| anyhow!("column {col} is NULL"))
    }

    pub fn oi(&self, col: &str) -> Result<Option<i64>> {
        match self {
            AnyRow::Sqlite(r) => Ok(r.try_get::<Option<i64>, _>(col)?),
            AnyRow::Pg(r) => {
                if let Ok(v) = r.try_get::<Option<i64>, _>(col) {
                    return Ok(v);
                }
                if let Ok(v) = r.try_get::<Option<i32>, _>(col) {
                    return Ok(v.map(i64::from));
                }
                Ok(r.try_get::<Option<i16>, _>(col)?.map(i64::from))
            }
        }
    }

    pub fn f(&self, col: &str) -> Result<f64> {
        match self {
            AnyRow::Sqlite(r) => Ok(r.try_get::<f64, _>(col)?),
            AnyRow::Pg(r) => {
                if let Ok(v) = r.try_get::<f64, _>(col) {
                    return Ok(v);
                }
                Ok(f64::from(r.try_get::<f32, _>(col)?))
            }
        }
    }

    /// JSON column as a parsed value (`text` on SQLite, `jsonb` on Postgres).
    pub fn j(&self, col: &str) -> Result<serde_json::Value> {
        Ok(match self {
            AnyRow::Sqlite(r) => serde_json::from_str(&r.try_get::<String, _>(col)?)?,
            AnyRow::Pg(r) => r.try_get::<serde_json::Value, _>(col)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pg_placeholders_get_casts() {
        let sql = pg_sql(
            "INSERT INTO t (a,b,c,d,e) VALUES (?,?,?,?,?)",
            &[
                Val::text("x"),
                Val::Int(1),
                Val::Real(1.0),
                Val::Json("[]".into()),
                Val::OptInt(None),
            ],
        );
        assert_eq!(
            sql,
            "INSERT INTO t (a,b,c,d,e) VALUES ($1,$2::bigint,$3::double precision,$4::jsonb,$5::bigint)"
        );
    }
}
