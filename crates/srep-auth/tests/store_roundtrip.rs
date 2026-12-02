//! Exercises every `AuthStore` method on whichever database `SREP_DATABASE_URL`
//! selects (SQLite by default, Postgres when it is a postgres URL), so the two
//! dialects cannot drift apart again.

use std::path::PathBuf;
use std::sync::Arc;

use srep_auth::limiters::AuthLimiters;
use srep_auth::session::SessionRow;
use srep_auth::state::AppState;
use srep_auth::store::AuthStore;
use srep_auth::types::{
    ApiTokenRow, ChallengePurpose, CredentialRow, DeleteCredentialResult, PairingCodeRow,
    RecoveryRow,
};
use srep_auth::webauthn::WebAuthnState;
use srep_config::{AuthConfig, Config, DatabaseConfig, LogLevel};
use srep_db::{connect, run_migrations, DbPool};
use uuid::Uuid;

/// A Postgres run shares one database across tests and test binaries.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn is_postgres() -> bool {
    let url = std::env::var("SREP_DATABASE_URL").unwrap_or_default();
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

fn config(dir: &tempfile::TempDir) -> Config {
    let postgres = is_postgres();
    Config {
        database: if postgres {
            DatabaseConfig::Postgres {
                url: std::env::var("SREP_DATABASE_URL").unwrap(),
            }
        } else {
            DatabaseConfig::Sqlite {
                path: dir.path().join("test.db"),
            }
        },
        log_level: LogLevel::Info,
        migrations_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(if postgres {
            "../../migrations/postgres"
        } else {
            "../../migrations/sqlite"
        })),
        migrate_on_start: true,
        auth: AuthConfig {
            origin: "http://localhost:3000".into(),
            rp_id: "localhost".into(),
            rp_name: "srep".into(),
        },
        media_dir: dir.path().join("media"),
        media_max_bytes: 1,
        import_max_bytes: 1,
        host: "127.0.0.1".into(),
        port: 0,
    }
}

const AUTH_TABLES: [&str; 6] = [
    "session",
    "auth_credential",
    "auth_recovery",
    "auth_challenge",
    "api_token",
    "pairing_code",
];

async fn wipe(pool: &DbPool) {
    for table in AUTH_TABLES {
        let sql = format!("DELETE FROM {table}");
        match pool {
            DbPool::Sqlite(p) => sqlx::query(&sql).execute(p).await.map(|_| ()),
            DbPool::Postgres(p) => sqlx::query(&sql).execute(p).await.map(|_| ()),
        }
        .unwrap();
    }
    let sql = "DELETE FROM app_settings WHERE key LIKE 'auth.%'";
    match pool {
        DbPool::Sqlite(p) => sqlx::query(sql).execute(p).await.map(|_| ()),
        DbPool::Postgres(p) => sqlx::query(sql).execute(p).await.map(|_| ()),
    }
    .unwrap();
}

struct Env {
    state: AppState,
    config: Config,
    _dir: tempfile::TempDir,
}

impl Drop for Env {
    /// Leave nothing behind in a shared Postgres database, even on panic.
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

async fn setup() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = config(&dir);
    let pool = connect(&config).await.unwrap();
    run_migrations(&pool, &config).await.unwrap();
    wipe(&pool).await;
    let state = AppState {
        config: Arc::new(config.clone()),
        db: pool,
        webauthn: Arc::new(WebAuthnState::new(&config.auth).unwrap()),
        setup_token: Default::default(),
        limiters: Arc::new(AuthLimiters::new()),
    };
    Env {
        state,
        config,
        _dir: dir,
    }
}

fn credential(n: u8, nickname: &str) -> CredentialRow {
    CredentialRow {
        id: Uuid::new_v4(),
        credential_id: format!("cred-{n}-{}", Uuid::new_v4()),
        public_key: "{}".into(),
        sign_count: 0,
        transports: vec!["internal".into(), "usb".into()],
        kind: "passkey".into(),
        nickname: nickname.into(),
        created_at: 1_000 + i64::from(n),
        last_used_at: None,
    }
}

fn session(now: i64) -> SessionRow {
    SessionRow {
        id: Uuid::new_v4(),
        token_hash: format!("hash-{}", Uuid::new_v4()),
        created_at: now,
        last_seen_at: now,
        expires_at: now + 1_000_000,
        user_agent: "test-agent".into(),
    }
}

fn recovery() -> Vec<RecoveryRow> {
    (0..3)
        .map(|n| RecoveryRow {
            id: Uuid::new_v4(),
            code_hash: format!("code-hash-{n}-{}", Uuid::new_v4()),
        })
        .collect()
}

#[tokio::test]
async fn settings_round_trip_and_setup_lock() {
    let _guard = LOCK.lock().await;
    let env = setup().await;
    let store: AuthStore = env.state.auth_store();

    assert_eq!(store.get_setting("auth.probe").await.unwrap(), None);
    store.set_setting("auth.probe", "plain text").await.unwrap();
    assert_eq!(
        store.get_setting("auth.probe").await.unwrap().as_deref(),
        Some("plain text")
    );
    store.set_setting("auth.probe", "second").await.unwrap();
    assert_eq!(
        store.get_setting("auth.probe").await.unwrap().as_deref(),
        Some("second")
    );
    store.delete_setting("auth.probe").await.unwrap();
    assert_eq!(store.get_setting("auth.probe").await.unwrap(), None);

    assert!(!store.is_setup_complete().await.unwrap());
    store.arm_setup("token-hash").await.unwrap();
    assert_eq!(
        store.get_setup_token_hash().await.unwrap().as_deref(),
        Some("token-hash")
    );

    let user = store.get_or_create_user_id().await.unwrap();
    assert_eq!(store.get_or_create_user_id().await.unwrap(), user);

    store.mark_setup_complete().await.unwrap();
    assert!(store.is_setup_complete().await.unwrap());
}

#[tokio::test]
async fn complete_setup_then_session_credential_and_recovery_lifecycle() {
    let _guard = LOCK.lock().await;
    let env = setup().await;
    let store = env.state.auth_store();
    store.arm_setup("token-hash").await.unwrap();

    let first = credential(1, "laptop");
    let codes = recovery();
    let first_session = session(5_000);
    assert!(store
        .complete_setup(&first, &codes, &first_session)
        .await
        .unwrap());
    assert!(store.is_setup_complete().await.unwrap());
    assert_eq!(
        store.get_setup_token_hash().await.unwrap(),
        None,
        "completing setup clears the setup token"
    );
    assert!(
        !store
            .complete_setup(&credential(2, "again"), &[], &session(6_000))
            .await
            .unwrap(),
        "setup can only complete once"
    );

    // Sessions.
    let found = store
        .get_session_by_token_hash(&first_session.token_hash)
        .await
        .unwrap()
        .expect("session stored by complete_setup");
    assert_eq!(found.id, first_session.id);
    assert_eq!(found.user_agent, "test-agent");
    store.touch_session(found.id, 9_000).await.unwrap();
    let touched = store
        .get_session_by_token_hash(&first_session.token_hash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(touched.last_seen_at, 9_000);
    let second_session = session(7_000);
    store.insert_session(&second_session).await.unwrap();
    store.delete_session(found.id).await.unwrap();
    assert!(store
        .get_session_by_token_hash(&first_session.token_hash)
        .await
        .unwrap()
        .is_none());
    store.delete_all_sessions().await.unwrap();
    assert!(store
        .get_session_by_token_hash(&second_session.token_hash)
        .await
        .unwrap()
        .is_none());

    // Credentials.
    assert_eq!(store.count_credentials().await.unwrap(), 1);
    let listed = store.list_credentials().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, first.id);
    assert_eq!(listed[0].transports, first.transports);
    let by_cred_id = store
        .get_credential_by_credential_id(&first.credential_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_cred_id.id, first.id);
    let by_id = store.get_credential_by_id(first.id).await.unwrap().unwrap();
    assert_eq!(by_id.nickname, "laptop");

    let second = credential(2, "phone");
    store.insert_credential(&second).await.unwrap();
    assert_eq!(store.count_credentials().await.unwrap(), 2);
    assert!(store.rename_credential(second.id, "tablet").await.unwrap());
    assert!(!store
        .rename_credential(Uuid::new_v4(), "nobody")
        .await
        .unwrap());
    assert_eq!(
        store
            .get_credential_by_id(second.id)
            .await
            .unwrap()
            .unwrap()
            .nickname,
        "tablet"
    );

    // The sign counter only moves forward (and zero stays zero).
    assert!(store.update_sign_count(second.id, 5, 100).await.unwrap());
    assert!(!store.update_sign_count(second.id, 5, 101).await.unwrap());
    assert!(!store.update_sign_count(second.id, 3, 102).await.unwrap());
    assert!(store.update_sign_count(second.id, 6, 103).await.unwrap());
    let after = store
        .get_credential_by_id(second.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((after.sign_count, after.last_used_at), (6, Some(103)));
    assert!(store.update_sign_count(first.id, 0, 104).await.unwrap());

    assert_eq!(
        store
            .delete_credential_unless_last(second.id)
            .await
            .unwrap(),
        DeleteCredentialResult::Deleted
    );
    assert_eq!(
        store.delete_credential_unless_last(first.id).await.unwrap(),
        DeleteCredentialResult::LastCredential
    );
    assert_eq!(
        store
            .delete_credential_unless_last(Uuid::new_v4())
            .await
            .unwrap(),
        DeleteCredentialResult::NotFound
    );

    // Recovery codes are single use.
    let unused = store.list_unused_recovery().await.unwrap();
    assert_eq!(unused.len(), codes.len());
    assert!(store.consume_recovery(codes[0].id, 200).await.unwrap());
    assert!(!store.consume_recovery(codes[0].id, 201).await.unwrap());
    assert_eq!(
        store.list_unused_recovery().await.unwrap().len(),
        codes.len() - 1
    );
}

#[tokio::test]
async fn challenges_are_single_use_and_prunable() {
    let _guard = LOCK.lock().await;
    let env = setup().await;
    let store = env.state.auth_store();

    store
        .insert_challenge("chal-1", "payload", ChallengePurpose::Login, 10_000)
        .await
        .unwrap();
    store
        .insert_challenge("chal-old", "payload", ChallengePurpose::Setup, 10)
        .await
        .unwrap();
    store.prune_challenges(1_000).await.unwrap();
    assert!(
        store.consume_challenge("chal-old").await.unwrap().is_none(),
        "expired challenge pruned"
    );
    let taken = store.consume_challenge("chal-1").await.unwrap().unwrap();
    assert_eq!(taken.expires_at, 10_000);
    assert!(store.consume_challenge("chal-1").await.unwrap().is_none());
}

#[tokio::test]
async fn api_tokens_and_pairing_codes() {
    let _guard = LOCK.lock().await;
    let env = setup().await;
    let store = env.state.auth_store();

    let token = ApiTokenRow {
        id: Uuid::new_v4(),
        token_hash: format!("tok-{}", Uuid::new_v4()),
        name: "iPhone".into(),
        created_at: 1,
        last_used_at: None,
        revoked_at: None,
    };
    store.insert_api_token(&token).await.unwrap();
    let found = store
        .get_api_token_by_token_hash(&token.token_hash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, token.id);
    assert_eq!(store.list_api_tokens().await.unwrap().len(), 1);
    assert_eq!(store.count_active_api_tokens().await.unwrap(), 1);
    assert!(store.rename_api_token(token.id, "iPad").await.unwrap());
    store.touch_api_token(token.id, 50).await.unwrap();
    let renamed = store.list_api_tokens().await.unwrap().remove(0);
    assert_eq!(
        (renamed.name.as_str(), renamed.last_used_at),
        ("iPad", Some(50))
    );
    assert!(store.revoke_api_token(token.id, 60).await.unwrap());
    assert_eq!(store.count_active_api_tokens().await.unwrap(), 0);
    assert!(!store.revoke_api_token(token.id, 61).await.unwrap());

    let code = PairingCodeRow {
        id: Uuid::new_v4(),
        code_hash: format!("pair-{}", Uuid::new_v4()),
        name: "Pixel".into(),
        created_at: 1,
        expires_at: 1_000,
        consumed_at: None,
    };
    store.insert_pairing_code(&code).await.unwrap();
    let open = store
        .get_open_pairing_code_by_hash(&code.code_hash, 500)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(open.id, code.id);
    assert!(store.consume_pairing_code(code.id, 501).await.unwrap());
    assert!(!store.consume_pairing_code(code.id, 502).await.unwrap());
    assert!(store
        .get_open_pairing_code_by_hash(&code.code_hash, 503)
        .await
        .unwrap()
        .is_none());

    let other = PairingCodeRow {
        id: Uuid::new_v4(),
        code_hash: format!("pair-{}", Uuid::new_v4()),
        ..code.clone()
    };
    store.insert_pairing_code(&other).await.unwrap();
    store.invalidate_open_pairing_codes(600).await.unwrap();
    assert!(store
        .get_open_pairing_code_by_hash(&other.code_hash, 601)
        .await
        .unwrap()
        .is_none());
    store.prune_pairing_codes(10_000).await.unwrap();
}
