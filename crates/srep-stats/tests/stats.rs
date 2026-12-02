//! Stats + optimizer against a seeded database (SQLite, or Postgres via SREP_DATABASE_URL).

use srep_auth::limiters::AuthLimiters;
use srep_auth::state::AppState;
use srep_auth::webauthn::WebAuthnState;
use srep_config::{AuthConfig, Config, DatabaseConfig, LogLevel};
use srep_db::{connect, run_migrations, DbPool};
use srep_domain::builtin::{BASIC_ID, DEFAULT_PRESET_ID};
use srep_domain::core::validation::{DeckCreateInput, NoteCreateInput};
use srep_domain::deps::DomainCtx;
use srep_domain::service::{decks, notes};
use srep_domain::store::DomainStore;
use srep_stats::optimizer::MIN_REVIEWS_FOR_OPTIMIZE;
use srep_stats::service::{self, StatsError};
use std::path::PathBuf;
use std::sync::Arc;

const DAY: i64 = 86_400_000;
// 2026-03-01T12:00:00Z; default study settings are UTC with a 04:00 rollover.
const NOW: i64 = 1_772_366_400_000;

/// SQLite by default. With `SREP_DATABASE_URL=postgres://…` the same tests run
/// on Postgres, each in its own freshly created database so they can run in
/// parallel.
async fn test_pool() -> (DbPool, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let url = std::env::var("SREP_DATABASE_URL").unwrap_or_default();
    let postgres = url.starts_with("postgres://") || url.starts_with("postgresql://");
    let database = if postgres {
        let name = format!("srep_stats_{}", uuid::Uuid::new_v4().simple());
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
        auth: AuthConfig {
            origin: "http://localhost:3000".into(),
            rp_id: "localhost".into(),
            rp_name: "srep".into(),
        },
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

fn app_state(pool: &DbPool) -> AppState {
    let auth = AuthConfig {
        origin: "http://localhost:3000".into(),
        rp_id: "localhost".into(),
        rp_name: "srep".into(),
    };
    AppState {
        config: Arc::new(Config {
            database: DatabaseConfig::Sqlite {
                path: PathBuf::from("/tmp/unused.db"),
            },
            log_level: LogLevel::Info,
            migrations_dir: None,
            migrate_on_start: false,
            auth: auth.clone(),
            media_dir: PathBuf::from("/tmp/media"),
            media_max_bytes: 1,
            import_max_bytes: 1,
            host: "127.0.0.1".into(),
            port: 0,
        }),
        db: pool.clone(),
        webauthn: Arc::new(WebAuthnState::new(&auth).unwrap()),
        setup_token: Default::default(),
        limiters: Arc::new(AuthLimiters::new()),
    }
}

/// Deterministic pseudo-random ratings: ~80% Good/Easy, the rest Again/Hard.
fn rating(seed: u64) -> i64 {
    let x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
        >> 33;
    match x % 10 {
        0 => 1,
        1 => 2,
        2..=7 => 3,
        _ => 4,
    }
}

struct Seed {
    card_ids: Vec<String>,
}

/// Creates one deck with `cards` Basic notes, all in the default preset.
async fn seed_cards(pool: &DbPool, cards: usize) -> Seed {
    let state = app_state(pool);
    let ctx = DomainCtx::new(&state);
    let deck = decks::create_deck(
        &ctx,
        DeckCreateInput {
            name: "Seeded".into(),
            parent_id: None,
            preset_id: Some(DEFAULT_PRESET_ID.into()),
            description: None,
        },
    )
    .await
    .unwrap();
    for i in 0..cards {
        notes::create_note(
            &ctx,
            NoteCreateInput {
                note_type_id: BASIC_ID.into(),
                deck_id: deck.id.clone(),
                fields: vec![format!("front {i}"), format!("back {i}")],
                tags: vec![],
            },
        )
        .await
        .unwrap();
    }
    let card_ids: Vec<String> = match pool {
        DbPool::Sqlite(p) => sqlx::query_scalar("SELECT id FROM card ORDER BY id")
            .fetch_all(p)
            .await
            .unwrap(),
        DbPool::Postgres(p) => sqlx::query_scalar("SELECT id FROM card ORDER BY id")
            .fetch_all(p)
            .await
            .unwrap(),
    };
    assert_eq!(card_ids.len(), cards);
    Seed { card_ids }
}

enum Arg {
    I64(i64),
    OptI64(Option<i64>),
    Text(String),
}

/// Runs `sql` written with `?` placeholders on either backend.
async fn exec(pool: &DbPool, sql: &str, args: Vec<Arg>) {
    macro_rules! run {
        ($p:expr, $sql:expr) => {{
            let mut q = sqlx::query(&$sql);
            for a in args {
                q = match a {
                    Arg::I64(v) => q.bind(v),
                    Arg::OptI64(v) => q.bind(v),
                    Arg::Text(v) => q.bind(v),
                };
            }
            q.execute($p)
                .await
                .unwrap_or_else(|e| panic!("SQL failed ({}): {e}", $sql));
        }};
    }
    match pool {
        DbPool::Sqlite(p) => run!(p, sql),
        DbPool::Postgres(p) => {
            let mut n = 0;
            let pg: String = sql
                .chars()
                .map(|c| {
                    if c == '?' {
                        n += 1;
                        format!("${n}")
                    } else {
                        c.to_string()
                    }
                })
                .collect();
            run!(p, pg)
        }
    }
}

async fn insert_review(
    pool: &DbPool,
    id: &str,
    card_id: &str,
    at: i64,
    rating: i64,
    state_before: &str,
    elapsed_ms: i64,
) {
    exec(
        pool,
        "INSERT INTO review_log (id, card_id, reviewed_at, rating, state_before, due_before, \
         stability_before, difficulty_before, elapsed_ms, interval_after) \
         VALUES (?, ?, ?, ?, ?, 0, 0, 0, ?, 0)",
        vec![
            Arg::Text(id.into()),
            Arg::Text(card_id.into()),
            Arg::I64(at),
            Arg::I64(rating),
            Arg::Text(state_before.into()),
            Arg::I64(elapsed_ms),
        ],
    )
    .await;
}

async fn set_card(
    pool: &DbPool,
    card_id: &str,
    sched: &str,
    state: &str,
    due: i64,
    last: Option<i64>,
) {
    exec(
        pool,
        "UPDATE card SET sched_state = ?, state = ?, due = ?, last_review = ?, stability = 0 \
         WHERE id = ?",
        vec![
            Arg::Text(sched.into()),
            Arg::Text(state.into()),
            Arg::I64(due),
            Arg::OptI64(last),
            Arg::Text(card_id.into()),
        ],
    )
    .await;
}

#[tokio::test]
async fn empty_database_returns_zeroed_stats() {
    let (pool, _dir) = test_pool().await;
    let today = service::today(&pool, NOW).await.unwrap();
    assert_eq!((today.reviews, today.minutes), (0, 0));
    assert_eq!(service::streak(&pool, NOW).await.unwrap().longest, 0);
    let r = service::retention(&pool, None).await.unwrap();
    assert_eq!((r.desired, r.true_retention), (0.9, None));
    let cells = service::heatmap(&pool, NOW, 30).await.unwrap();
    assert_eq!(cells.len(), 30);
    assert!(cells.iter().all(|c| c.count == 0));
    assert_eq!(service::forecast(&pool, NOW, 7).await.unwrap().len(), 8);
    assert!(matches!(
        service::retention(&pool, Some("00000000-0000-4000-8000-0000000000ff")).await,
        Err(StatsError::NotFound)
    ));
}

#[tokio::test]
async fn seeded_stats_match_independent_numbers() {
    let (pool, _dir) = test_pool().await;
    let seed = seed_cards(&pool, 4).await;
    let [a, b, c, d] = [
        &seed.card_ids[0],
        &seed.card_ids[1],
        &seed.card_ids[2],
        &seed.card_ids[3],
    ];

    // Reviews (study days are UTC with a 04:00 rollover; NOW is 12:00 so
    // `NOW - k*DAY` falls on the study day k days ago).
    // today: 3 reviews, 90s total -> 2 minutes (1.5 rounds up)
    insert_review(&pool, "r1", a, NOW - 1_000, 3, "review", 30_000).await;
    insert_review(&pool, "r2", b, NOW - 2_000, 1, "new", 45_000).await;
    insert_review(&pool, "r3", c, NOW - 3_000, 4, "review", 15_000).await;
    // yesterday and the day before: keeps a 3-day streak alive through today
    insert_review(&pool, "r4", a, NOW - DAY, 3, "review", 1_000).await;
    insert_review(&pool, "r5", a, NOW - 2 * DAY, 1, "review", 1_000).await;
    // an older isolated day
    insert_review(&pool, "r6", d, NOW - 10 * DAY, 3, "review", 1_000).await;

    let today = service::today(&pool, NOW).await.unwrap();
    assert_eq!(
        (
            today.reviews,
            today.new,
            today.again,
            today.good,
            today.easy
        ),
        (3, 1, 1, 1, 1)
    );
    assert_eq!(today.elapsed_ms, 90_000);
    assert_eq!(today.minutes, 2);

    let streak = service::streak(&pool, NOW).await.unwrap();
    assert_eq!((streak.current, streak.longest), (3, 3));

    // Retention: review-state answers = r1,r3,r4,r5,r6 -> 4 passes of 5... r5 is
    // rating 1 so passes are r1,r3,r4,r6 = 4 of 5.
    let r = service::retention(&pool, None).await.unwrap();
    assert_eq!((r.mature_reviews, r.passed), (5, 4));
    assert!((r.true_retention.unwrap() - 0.8).abs() < 1e-12);
    let by_preset = service::retention(&pool, Some(DEFAULT_PRESET_ID))
        .await
        .unwrap();
    assert_eq!(by_preset.mature_reviews, 5);

    let cells = service::heatmap(&pool, NOW, 14).await.unwrap();
    assert_eq!(cells.len(), 14);
    let counts: Vec<u32> = cells.iter().map(|c| c.count).collect();
    assert_eq!(counts.iter().sum::<u32>(), 6);
    assert_eq!(counts[13], 3); // today
    assert_eq!(counts[12], 1);
    assert_eq!(counts[11], 1);
    assert_eq!(counts[3], 1); // 10 days ago
    assert_eq!(cells[13].date, "2026-03-01");
    // A shorter window drops the older review.
    let short = service::heatmap(&pool, NOW, 5).await.unwrap();
    assert_eq!(short.iter().map(|c| c.count).sum::<u32>(), 5);

    // Forecast and distribution from card state.
    set_card(
        &pool,
        a,
        "review",
        "review",
        NOW - 2 * DAY,
        Some(NOW - 12 * DAY),
    )
    .await; // overdue, 10d interval
    set_card(
        &pool,
        b,
        "review",
        "review",
        NOW + 2 * DAY,
        Some(NOW - 5 * DAY),
    )
    .await; // 7d interval
    set_card(&pool, c, "review", "suspended", NOW + DAY, Some(NOW - DAY)).await; // parked
                                                                                 // d stays new.
    let days = service::forecast(&pool, NOW, 7).await.unwrap();
    assert_eq!(days[0].due, 1, "overdue card counts toward today");
    assert_eq!(days[2].due, 1);
    assert_eq!(days.iter().map(|d| d.due).sum::<u32>(), 2);

    let dist = service::distribution(&pool, NOW).await.unwrap();
    assert_eq!(dist.by_state["new"], 1);
    assert_eq!(dist.by_state["review"], 2);
    let buckets: Vec<u32> = dist.interval_buckets.iter().map(|b| b.count).collect();
    assert_eq!(buckets, vec![0, 1, 1, 0, 0]); // 7d -> "1–7d", 10d -> "8–30d"
}

#[tokio::test]
async fn trashed_notes_are_excluded() {
    let (pool, _dir) = test_pool().await;
    let seed = seed_cards(&pool, 1).await;
    insert_review(
        &pool,
        "r1",
        &seed.card_ids[0],
        NOW - 1_000,
        3,
        "review",
        1_000,
    )
    .await;
    assert_eq!(service::today(&pool, NOW).await.unwrap().reviews, 1);
    exec(&pool, "UPDATE note SET deleted_at = ?", vec![Arg::I64(NOW)]).await;
    assert_eq!(service::today(&pool, NOW).await.unwrap().reviews, 0);
}

/// 80 cards x 4 reviews = 320 reviews over ~2 months. The optimizer's outlier
/// filter drops small (first rating, first gap) groups, so first reviews are
/// always Good and the first gap cycles through four values (20 cards each).
const HISTORY_CARDS: usize = 80;
const HISTORY_REVIEWS: usize = HISTORY_CARDS * 4;

async fn seed_history(pool: &DbPool) {
    let seed = seed_cards(pool, HISTORY_CARDS).await;
    for (i, card) in seed.card_ids.iter().enumerate() {
        let gaps = [1 + (i % 4) as i64, 5 + (i % 3) as i64, 10 + (i % 5) as i64];
        let mut day = 70i64;
        for j in 0..4usize {
            if j > 0 {
                day -= gaps[j - 1];
            }
            insert_review(
                pool,
                &format!("h-{i}-{j}"),
                card,
                NOW - day * DAY + (i as i64) * 60_000,
                if j == 0 {
                    3
                } else {
                    rating((i * 7 + j) as u64)
                },
                if j == 0 { "new" } else { "review" },
                5_000,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn optimizer_is_gated_below_the_minimum_review_count() {
    let (pool, _dir) = test_pool().await;
    let seed = seed_cards(&pool, 1).await;
    for i in 0..(MIN_REVIEWS_FOR_OPTIMIZE - 1) {
        insert_review(
            &pool,
            &format!("g{i}"),
            &seed.card_ids[0],
            NOW - (i as i64 + 1) * DAY,
            3,
            "review",
            1,
        )
        .await;
    }
    let err = service::optimizer_preview(&pool, DEFAULT_PRESET_ID, NOW, "t".into())
        .await
        .unwrap_err();
    match err {
        StatsError::InsufficientReviews { review_count } => {
            assert_eq!(review_count, MIN_REVIEWS_FOR_OPTIMIZE - 1)
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(
        service::optimizer_preview(
            &pool,
            "00000000-0000-4000-8000-0000000000ff",
            NOW,
            "t".into()
        )
        .await,
        Err(StatsError::NotFound)
    ));
}

#[tokio::test]
async fn optimizer_preview_then_apply_updates_the_preset_once() {
    let (pool, _dir) = test_pool().await;
    seed_history(&pool).await;

    let preview = service::optimizer_preview(&pool, DEFAULT_PRESET_ID, NOW, "tok-1".into())
        .await
        .unwrap();
    assert_eq!(preview.review_count, HISTORY_REVIEWS);
    assert_eq!(preview.min_reviews, MIN_REVIEWS_FOR_OPTIMIZE);
    assert_eq!(preview.comparison.proposed.fsrs_params.len(), 21);
    assert_eq!(preview.comparison.current.fsrs_params.len(), 21);
    assert!(preview.comparison.proposed.log_loss.is_some());
    assert!(preview.comparison.current.log_loss.is_some());
    assert!(preview.comparison.training_items > 0);
    assert_ne!(
        preview.comparison.proposed.fsrs_params, preview.comparison.current.fsrs_params,
        "a trained proposal should differ from the defaults"
    );

    // Previewing does not modify the preset.
    let store = DomainStore::new(&pool);
    assert!(store
        .get_preset(DEFAULT_PRESET_ID)
        .await
        .unwrap()
        .unwrap()
        .fsrs_params
        .is_none());

    // Wrong preset / unknown token are rejected and do not consume the token.
    assert!(matches!(
        service::optimizer_apply(&pool, DEFAULT_PRESET_ID, "nope", NOW).await,
        Err(StatsError::PreviewExpired)
    ));
    service::optimizer_apply(&pool, DEFAULT_PRESET_ID, "tok-1", NOW + 1)
        .await
        .unwrap();
    let applied = store.get_preset(DEFAULT_PRESET_ID).await.unwrap().unwrap();
    let stored = applied.fsrs_params.expect("params stored");
    assert_eq!(stored.len(), 21);
    for (a, b) in stored.iter().zip(&preview.comparison.proposed.fsrs_params) {
        assert!((a - b).abs() < 1e-9, "{a} vs {b}"); // stored as JSON text
    }

    // Single use.
    assert!(matches!(
        service::optimizer_apply(&pool, DEFAULT_PRESET_ID, "tok-1", NOW + 2).await,
        Err(StatsError::PreviewExpired)
    ));
}

#[tokio::test]
async fn optimizer_apply_rejects_expired_and_stale_previews() {
    let (pool, _dir) = test_pool().await;
    seed_history(&pool).await;
    service::optimizer_preview(&pool, DEFAULT_PRESET_ID, NOW, "tok-old".into())
        .await
        .unwrap();
    // 16 minutes later the preview has expired.
    assert!(matches!(
        service::optimizer_apply(&pool, DEFAULT_PRESET_ID, "tok-old", NOW + 16 * 60_000).await,
        Err(StatsError::PreviewExpired)
    ));

    // A preset edited after the preview invalidates it.
    service::optimizer_preview(&pool, DEFAULT_PRESET_ID, NOW, "tok-stale".into())
        .await
        .unwrap();
    let store = DomainStore::new(&pool);
    let mut preset = store.get_preset(DEFAULT_PRESET_ID).await.unwrap().unwrap();
    preset.fsrs_params = Some(srep_study::sched::DEFAULT_W.to_vec());
    store.update_preset(&preset).await.unwrap();
    assert!(matches!(
        service::optimizer_apply(&pool, DEFAULT_PRESET_ID, "tok-stale", NOW + 1).await,
        Err(StatsError::PresetChanged)
    ));
}
