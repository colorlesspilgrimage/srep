#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::middleware::Next;
use axum::Router;
use http_body_util::BodyExt;
use srep_auth::limiters::AuthLimiters;
use srep_auth::middleware::RequestAuth;
use srep_auth::state::AppState;
use srep_auth::webauthn::WebAuthnState;
use srep_config::{AuthConfig, Config, DatabaseConfig, LogLevel};
use srep_db::{connect, run_migrations, DbPool};
use srep_domain::store::DomainStore;
use srep_import::sql::{AnyTx, Val};
use tower::ServiceExt;

/// Serialises DB tests: a Postgres run shares one database across tests.
pub static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];

pub struct Env {
    pub pool: DbPool,
    pub state: AppState,
    pub dir: tempfile::TempDir,
    pub config: Config,
}

/// Postgres runs share one database across test binaries (the CI job runs
/// `cargo test --workspace` against a single DB), and the fixtures here use
/// fixed ids that other crates' tests also use. Leave nothing behind, even
/// when an assertion panics: wipe on drop through a fresh pool on its own
/// thread and runtime, since the test's runtime is blocked while dropping.
impl Drop for Env {
    fn drop(&mut self) {
        if !is_postgres() {
            return;
        }
        let config = self.config.clone();
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                if let Ok(pool) = connect(&config).await {
                    wipe(&pool).await;
                }
            });
        })
        .join();
    }
}

pub fn is_postgres() -> bool {
    let url = std::env::var("SREP_DATABASE_URL").unwrap_or_default();
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

pub async fn setup(import_max_bytes: u64) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let url = std::env::var("SREP_DATABASE_URL").unwrap_or_default();
    let postgres = is_postgres();
    let database = if postgres {
        DatabaseConfig::Postgres { url }
    } else {
        DatabaseConfig::Sqlite {
            path: dir.path().join("test.db"),
        }
    };
    // Uploads are spooled here. Tests that use `setup` hold `LOCK`, so the
    // process-wide variable always points at the running test's directory.
    std::env::set_var("SREP_IMPORT_TMP_DIR", dir.path().join("import-tmp"));
    let migrations = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(if postgres {
        "../../migrations/postgres"
    } else {
        "../../migrations/sqlite"
    });
    let config = Config {
        database,
        log_level: LogLevel::Info,
        migrations_dir: Some(migrations),
        migrate_on_start: true,
        auth: AuthConfig {
            origin: "http://localhost:3000".into(),
            rp_id: "localhost".into(),
            rp_name: "srep".into(),
        },
        media_dir: dir.path().join("media"),
        media_max_bytes: 1024 * 1024,
        import_max_bytes,
        host: "127.0.0.1".into(),
        port: 0,
    };
    let pool = connect(&config).await.unwrap();
    run_migrations(&pool, &config).await.unwrap();
    DomainStore::new(&pool).ensure_seeded().await.unwrap();
    wipe(&pool).await;
    let state = AppState {
        config: Arc::new(config.clone()),
        db: pool.clone(),
        webauthn: Arc::new(
            WebAuthnState::new(&AuthConfig {
                origin: "http://localhost:3000".into(),
                rp_id: "localhost".into(),
                rp_name: "srep".into(),
            })
            .unwrap(),
        ),
        setup_token: Default::default(),
        limiters: Arc::new(AuthLimiters::new()),
    };
    Env {
        pool,
        state,
        dir,
        config,
    }
}

/// Remove all user content, keeping the seeded built-ins.
pub async fn wipe(pool: &DbPool) {
    let mut tx = AnyTx::begin(pool, false).await.unwrap();
    for sql in [
        "DELETE FROM review_log",
        "DELETE FROM card",
        "DELETE FROM note_tag",
        "DELETE FROM note",
        "DELETE FROM deck",
        "DELETE FROM media",
        "DELETE FROM card_template WHERE note_type_id NOT IN ('00000000-0000-4000-8000-000000000011','00000000-0000-4000-8000-000000000012','00000000-0000-4000-8000-000000000013')",
        "DELETE FROM note_type WHERE id NOT IN ('00000000-0000-4000-8000-000000000011','00000000-0000-4000-8000-000000000012','00000000-0000-4000-8000-000000000013')",
        "DELETE FROM deck_preset WHERE id <> '00000000-0000-4000-8000-000000000001'",
    ] {
        tx.exec(sql, &[]).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// Router with the import routes; a layer injects an authenticated session
/// unless the request carries `x-test-anon`.
pub fn app(state: &AppState) -> Router {
    srep_import::router()
        .layer(axum::middleware::from_fn(
            |mut req: Request<Body>, next: Next| async move {
                if !req.headers().contains_key("x-test-anon") {
                    req.extensions_mut().insert(RequestAuth {
                        session_token: Some("test".into()),
                        csrf_token: Some("x".into()),
                        session_id: None,
                        bearer: None,
                    });
                }
                next.run(req).await
            },
        ))
        .with_state(state.clone())
}

pub struct Reply {
    pub status: StatusCode,
    pub body: Vec<u8>,
    pub headers: axum::http::HeaderMap,
}

impl Reply {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("not json: {}", String::from_utf8_lossy(&self.body)))
    }
}

pub async fn call(
    router: &Router,
    method: Method,
    uri: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
    anon: bool,
) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    if anon {
        req = req.header("x-test-anon", "1");
    }
    let resp = router
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Reply {
        status,
        body,
        headers,
    }
}

pub async fn get(router: &Router, uri: &str) -> Reply {
    call(router, Method::GET, uri, None, vec![], false).await
}

pub async fn post_bytes(router: &Router, uri: &str, bytes: Vec<u8>) -> Reply {
    call(
        router,
        Method::POST,
        uri,
        Some("application/octet-stream"),
        bytes,
        false,
    )
    .await
}

pub async fn apply(router: &Router, token: &str) -> Reply {
    call(
        router,
        Method::POST,
        "/api/import/apply",
        Some("application/json"),
        serde_json::to_vec(&serde_json::json!({ "importToken": token })).unwrap(),
        false,
    )
    .await
}

pub async fn count(pool: &DbPool, table: &str) -> i64 {
    let mut tx = AnyTx::begin(pool, true).await.unwrap();
    let rows = tx
        .fetch(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    rows[0].i("n").unwrap()
}

pub fn text(s: &str) -> Val {
    Val::text(s)
}
