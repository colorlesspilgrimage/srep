//! Browse search + bulk actions against a seeded database
//! (SQLite, or Postgres via SREP_DATABASE_URL).

use srep_auth::limiters::AuthLimiters;
use srep_auth::state::AppState;
use srep_auth::webauthn::WebAuthnState;
use srep_browse::bulk;
use srep_browse::search::search_browse;
use srep_config::{AuthConfig, Config, DatabaseConfig, LogLevel};
use srep_db::{connect, run_migrations, DbPool};
use srep_domain::builtin::BASIC_ID;
use srep_domain::core::validation::{DeckCreateInput, NoteCreateInput};
use srep_domain::deps::DomainCtx;
use srep_domain::service::{decks, notes};
use std::path::PathBuf;
use std::sync::Arc;

async fn test_pool() -> (DbPool, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let url = std::env::var("SREP_DATABASE_URL").unwrap_or_default();
    let postgres = url.starts_with("postgres://") || url.starts_with("postgresql://");
    let database = if postgres {
        let name = format!("srep_browse_{}", uuid::Uuid::new_v4().simple());
        let admin = sqlx::PgPool::connect(&url).await.unwrap();
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .unwrap();
        let (base, _) = url.rsplit_once('/').unwrap();
        DatabaseConfig::Postgres {
            url: format!("{base}/{name}"),
        }
    } else {
        DatabaseConfig::Sqlite {
            path: dir.path().join("test.db"),
        }
    };
    let config = Config {
        database,
        log_level: LogLevel::Info,
        migrations_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(if postgres {
            "../../migrations/postgres"
        } else {
            "../../migrations/sqlite"
        })),
        migrate_on_start: true,
        auth: auth_config(),
        media_dir: dir.path().join("media"),
        media_max_bytes: 1024,
        import_max_bytes: 1024,
        host: "127.0.0.1".into(),
        port: 0,
    };
    let pool = connect(&config).await.unwrap();
    run_migrations(&pool, &config).await.unwrap();
    (pool, dir)
}

fn auth_config() -> AuthConfig {
    AuthConfig {
        origin: "http://localhost:3000".into(),
        rp_id: "localhost".into(),
        rp_name: "srep".into(),
    }
}

fn app_state(pool: &DbPool) -> AppState {
    AppState {
        config: Arc::new(Config {
            database: DatabaseConfig::Sqlite {
                path: PathBuf::from("/tmp/unused.db"),
            },
            log_level: LogLevel::Info,
            migrations_dir: None,
            migrate_on_start: false,
            auth: auth_config(),
            media_dir: PathBuf::from("/tmp/media"),
            media_max_bytes: 1,
            import_max_bytes: 1,
            host: "127.0.0.1".into(),
            port: 0,
        }),
        db: pool.clone(),
        webauthn: Arc::new(WebAuthnState::new(&auth_config()).unwrap()),
        setup_token: Default::default(),
        limiters: Arc::new(AuthLimiters::new()),
    }
}

async fn exec(pool: &DbPool, sqlite: &str, postgres: &str, text: &str, int: i64) {
    match pool {
        DbPool::Sqlite(p) => {
            sqlx::query(sqlite)
                .bind(int)
                .bind(text)
                .execute(p)
                .await
                .unwrap();
        }
        DbPool::Postgres(p) => {
            sqlx::query(postgres)
                .bind(int)
                .bind(text)
                .execute(p)
                .await
                .unwrap();
        }
    }
}

struct Seeded {
    gato_note: String,
    perro_note: String,
    casa_note: String,
    perro_card: String,
}

async fn seed(pool: &DbPool) -> Seeded {
    let state = app_state(pool);
    let ctx = DomainCtx::new(&state);
    let spanish = make_deck(&ctx, "Spanish", None).await;
    let verbs = make_deck(&ctx, "Verbs", Some(spanish.clone())).await;
    let french = make_deck(&ctx, "French", None).await;
    let gato = make_note(&ctx, &spanish, "gato", &["animals"]).await;
    let perro = make_note(&ctx, &spanish, "perro", &[]).await;
    let casa = make_note(&ctx, &spanish, "<b>CASA</b>", &["Home"]).await;
    make_note(&ctx, &verbs, "correr", &[]).await;
    make_note(&ctx, &french, "chat", &["animals"]).await;
    let perro_card: String = match pool {
        DbPool::Sqlite(p) => sqlx::query_scalar("SELECT id FROM card WHERE note_id = ?")
            .bind(&perro)
            .fetch_one(p)
            .await
            .unwrap(),
        DbPool::Postgres(p) => sqlx::query_scalar("SELECT id FROM card WHERE note_id = $1")
            .bind(&perro)
            .fetch_one(p)
            .await
            .unwrap(),
    };
    exec(
        pool,
        "UPDATE card SET lapses = ? WHERE id = ?",
        "UPDATE card SET lapses = $1 WHERE id = $2",
        &perro_card,
        4,
    )
    .await;
    Seeded {
        gato_note: gato,
        perro_note: perro,
        casa_note: casa,
        perro_card,
    }
}

async fn make_deck(ctx: &DomainCtx<'_>, name: &str, parent_id: Option<String>) -> String {
    let input = DeckCreateInput {
        name: name.into(),
        parent_id,
        preset_id: None,
        description: None,
    };
    decks::create_deck(ctx, input).await.unwrap().id
}

async fn make_note(ctx: &DomainCtx<'_>, deck_id: &str, front: &str, tags: &[&str]) -> String {
    let input = NoteCreateInput {
        note_type_id: BASIC_ID.into(),
        deck_id: deck_id.into(),
        fields: vec![front.into(), format!("{front}-back")],
        tags: tags.iter().map(|t| t.to_string()).collect(),
    };
    notes::create_note(ctx, input).await.unwrap().id
}

async fn fronts(pool: &DbPool, q: &str) -> Vec<String> {
    let page = search_browse(pool, Some(q), 100, None)
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("{q:?} -> {e}"));
    let mut v: Vec<String> = page.rows.iter().map(|r| r.front_text.clone()).collect();
    v.sort();
    v
}

#[tokio::test]
async fn search_syntax_filters_rows() {
    let (pool, _dir) = test_pool().await;
    let s = seed(&pool).await;

    assert_eq!(
        fronts(&pool, "").await,
        ["CASA", "chat", "correr", "gato", "perro"]
    );
    assert_eq!(fronts(&pool, "tag:animals").await, ["chat", "gato"]);
    assert_eq!(fronts(&pool, "tag:ANIMALS").await, ["chat", "gato"]);
    assert_eq!(
        fronts(&pool, "tag:home").await,
        ["CASA"],
        "tags match case-insensitively"
    );
    // A deck filter includes its subtree.
    assert_eq!(
        fronts(&pool, "deck:Spanish").await,
        ["CASA", "correr", "gato", "perro"]
    );
    assert_eq!(fronts(&pool, "deck:Spanish::Verbs").await, ["correr"]);
    assert_eq!(fronts(&pool, "deck:French").await, ["chat"]);
    assert_eq!(
        fronts(&pool, "deck:Span").await,
        Vec::<String>::new(),
        "no partial deck names"
    );
    assert_eq!(fronts(&pool, "prop:lapses>3").await, ["perro"]);
    assert_eq!(
        fronts(&pool, "prop:lapses=0").await,
        ["CASA", "chat", "correr", "gato"]
    );
    assert_eq!(fronts(&pool, "is:new").await.len(), 5);
    assert_eq!(fronts(&pool, "is:suspended").await, Vec::<String>::new());
    assert_eq!(
        fronts(&pool, "is:due").await,
        Vec::<String>::new(),
        "new cards are not due"
    );
    // Free text is a case-insensitive substring over every field.
    assert_eq!(fronts(&pool, "casa").await, ["CASA"]);
    assert_eq!(fronts(&pool, "gato-back").await, ["gato"]);
    assert_eq!(fronts(&pool, "\"perro-back\"").await, ["perro"]);
    // Tokens AND together; wildcards in text are literal.
    assert_eq!(fronts(&pool, "deck:Spanish tag:animals").await, ["gato"]);
    assert_eq!(fronts(&pool, "%").await, Vec::<String>::new());
    assert_eq!(fronts(&pool, "_").await, Vec::<String>::new());
    let _ = (&s.gato_note, &s.casa_note);
}

#[tokio::test]
async fn bad_queries_and_cursors_are_rejected() {
    let (pool, _dir) = test_pool().await;
    for q in ["prop:lapses!", "is:learning", "tag:", "a\"b"] {
        assert_eq!(
            search_browse(&pool, Some(q), 10, None).await.unwrap().err(),
            Some("bad_query")
        );
    }
    assert_eq!(
        search_browse(&pool, None, 10, Some("not-a-uuid"))
            .await
            .unwrap()
            .err(),
        Some("bad_query")
    );
}

#[tokio::test]
async fn pages_by_card_id_cursor() {
    let (pool, _dir) = test_pool().await;
    seed(&pool).await;
    let first = search_browse(&pool, None, 2, None).await.unwrap().unwrap();
    assert_eq!(first.rows.len(), 2);
    let cursor = first.next_cursor.clone().expect("more pages");
    let second = search_browse(&pool, None, 2, Some(&cursor))
        .await
        .unwrap()
        .unwrap();
    let third = search_browse(&pool, None, 2, second.next_cursor.as_deref())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((second.rows.len(), third.rows.len()), (2, 1));
    assert!(third.next_cursor.is_none());
    let mut ids: Vec<&str> = [&first, &second, &third]
        .iter()
        .flat_map(|p| p.rows.iter().map(|r| r.card_id.as_str()))
        .collect();
    let sorted = {
        let mut s = ids.clone();
        s.sort();
        s
    };
    assert_eq!(ids, sorted, "ordered by card id");
    ids.dedup();
    assert_eq!(ids.len(), 5, "no duplicates across pages");
}

#[tokio::test]
async fn rows_carry_tags_and_safe_front_text() {
    let (pool, _dir) = test_pool().await;
    let s = seed(&pool).await;
    let page = search_browse(&pool, Some("tag:home"), 10, None)
        .await
        .unwrap()
        .unwrap();
    let row = &page.rows[0];
    assert_eq!(row.note_id, s.casa_note);
    assert_eq!(row.front_text, "CASA");
    assert_eq!(row.fields[0], "<b>CASA</b>", "raw fields stay available");
    assert_eq!(row.tags, ["Home"]);
    assert_eq!(row.deck_path, "Spanish");
    assert_eq!((row.state.as_str(), row.lapses), ("new", 0));
}

#[tokio::test]
async fn trashed_notes_drop_out_and_tag_bulk_edits_apply() {
    let (pool, _dir) = test_pool().await;
    let s = seed(&pool).await;
    let now = 1_772_366_400_000;
    let r = bulk::replace_note_tags(
        &pool,
        std::slice::from_ref(&s.gato_note),
        &["pets".into()],
        &["animals".into()],
        now,
    )
    .await
    .unwrap();
    assert_eq!(r, "ok");
    assert_eq!(fronts(&pool, "tag:pets").await, ["gato"]);
    assert_eq!(fronts(&pool, "tag:animals").await, ["chat"]);

    assert_eq!(
        bulk::trash_notes(&pool, std::slice::from_ref(&s.perro_note), now)
            .await
            .unwrap(),
        "ok"
    );
    assert!(!fronts(&pool, "").await.contains(&"perro".to_string()));
    // Trashing a missing/already-trashed note reports not_found and changes nothing.
    assert_eq!(
        bulk::trash_notes(&pool, &[s.perro_note.clone(), s.casa_note.clone()], now)
            .await
            .unwrap(),
        "not_found"
    );
    assert!(fronts(&pool, "").await.contains(&"CASA".to_string()));
    let _ = &s.perro_card;
}
