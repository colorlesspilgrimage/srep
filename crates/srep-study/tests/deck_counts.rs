mod common;

use common::{app_state, execute, now_ms, seed_card, seed_deck, test_pool, Arg, SeedIds};
use srep_auth::AppState;
use srep_db::DbPool;
use srep_study::deck_counts::{CountTriple, DeckCountRecord};
use srep_study::service;
use std::sync::Mutex;
use uuid::Uuid;

/// (deck id, note id) of every deck this file seeds, in creation order.
static SEEDED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

async fn seed(pool: &DbPool, cards: usize, new_per_day: i64, reviews_per_day: i64) -> SeedIds {
    let seeded = seed_deck(pool, cards, new_per_day, reviews_per_day).await;
    SEEDED
        .lock()
        .unwrap()
        .push((seeded.deck_id.clone(), seeded.note_id.clone()));
    seeded
}

/// The test database is shared by the other study tests (and, on Postgres,
/// by the whole workspace), whose queue and `study_verify` look at every
/// deck. Remove everything seeded here so they see only their own data.
async fn purge(pool: &DbPool) {
    let seeded: Vec<_> = SEEDED.lock().unwrap().drain(..).rev().collect();
    let sql = |sqlite: &'static str, postgres: &'static str| match pool.dialect() {
        "sqlite" => sqlite,
        _ => postgres,
    };
    for (deck_id, note_id) in seeded {
        let by = |value: &str| vec![Arg::Text(value.to_string())];
        execute(
            pool,
            sql(
                "DELETE FROM review_log WHERE card_id IN (SELECT id FROM card WHERE deck_id = ?)",
                "DELETE FROM review_log WHERE card_id IN (SELECT id FROM card WHERE deck_id = $1)",
            ),
            by(&deck_id),
        )
        .await;
        execute(
            pool,
            sql(
                "DELETE FROM card WHERE deck_id = ?",
                "DELETE FROM card WHERE deck_id = $1",
            ),
            by(&deck_id),
        )
        .await;
        execute(
            pool,
            sql(
                "DELETE FROM note WHERE id = ?",
                "DELETE FROM note WHERE id = $1",
            ),
            by(&note_id),
        )
        .await;
        execute(
            pool,
            sql(
                "DELETE FROM deck WHERE id = ?",
                "DELETE FROM deck WHERE id = $1",
            ),
            by(&deck_id),
        )
        .await;
    }
}

fn pick<'a>(rows: &'a [DeckCountRecord], id: &str) -> &'a DeckCountRecord {
    rows.iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("no count record for {id}"))
}

async fn set_state(pool: &DbPool, card_id: &str, state: &str, due: i64) {
    execute(
        pool,
        match pool.dialect() {
            "sqlite" => "UPDATE card SET state = ?, sched_state = ?, due = ? WHERE id = ?",
            _ => "UPDATE card SET state = $1, sched_state = $2, due = $3 WHERE id = $4",
        },
        vec![
            Arg::Text(state.into()),
            Arg::Text(state.into()),
            Arg::I64(due),
            Arg::Text(card_id.into()),
        ],
    )
    .await;
}

/// Make `child` a subdeck of `parent` (ids are text on both dialects).
async fn reparent(pool: &DbPool, child: &str, parent: &str) {
    execute(
        pool,
        match pool.dialect() {
            "sqlite" => {
                "UPDATE deck SET parent_id = ?, path = (SELECT p.path FROM deck p WHERE p.id = ?) || '::' || name WHERE id = ?"
            }
            _ => {
                "UPDATE deck SET parent_id = $1, path = (SELECT p.path FROM deck p WHERE p.id = $2) || '::' || name WHERE id = $3"
            }
        },
        vec![
            Arg::Text(parent.into()),
            Arg::Text(parent.into()),
            Arg::Text(child.into()),
        ],
    )
    .await;
}

async fn archive(pool: &DbPool, deck_id: &str) {
    execute(
        pool,
        match pool.dialect() {
            "sqlite" => "UPDATE deck SET archived_at = ? WHERE id = ?",
            _ => "UPDATE deck SET archived_at = $1 WHERE id = $2",
        },
        vec![Arg::I64(now_ms()), Arg::Text(deck_id.into())],
    )
    .await;
}

async fn counts_roll_up_and_respect_the_new_card_limit(pool: &DbPool, state: &AppState) {
    let now = now_ms();

    // Parent: 5 new cards but only 2 new per day, plus 1 review due now and 1
    // review due far in the future (not counted).
    let parent = seed(pool, 5, 2, 50).await;
    let due_review = seed_card(
        pool,
        &parent.deck_id,
        &parent.note_id,
        &parent.template_id,
        "review",
        "review",
        3,
        10,
    )
    .await;
    set_state(pool, &due_review, "review", now - 1_000).await;
    let future_review = seed_card(
        pool,
        &parent.deck_id,
        &parent.note_id,
        &parent.template_id,
        "review",
        "review",
        3,
        11,
    )
    .await;
    set_state(pool, &future_review, "review", now + 10 * 86_400_000).await;

    // Child: 3 new (limit 20), 1 learning due now.
    let child = seed(pool, 4, 20, 50).await;
    set_state(pool, &child.card_ids[0], "learning", now - 1_000).await;
    reparent(pool, &child.deck_id, &parent.deck_id).await;

    // Unrelated root with 1 new card.
    let other = seed(pool, 1, 20, 50).await;

    let rows = service::deck_counts(state).await.unwrap();

    // New-card limit caps the parent's own count; the review is counted.
    assert_eq!(
        pick(&rows, &parent.deck_id).own,
        CountTriple {
            new: 2,
            learning: 0,
            due: 1
        }
    );
    assert_eq!(
        pick(&rows, &child.deck_id).own,
        CountTriple {
            new: 3,
            learning: 1,
            due: 0
        }
    );
    // Rollup: parent subtree = parent own + child own.
    let parent_row = pick(&rows, &parent.deck_id);
    assert_eq!(
        parent_row.subtree,
        CountTriple {
            new: 5,
            learning: 1,
            due: 1
        }
    );
    assert_eq!(parent_row.parent_id, None);
    assert_eq!(
        pick(&rows, &child.deck_id).parent_id.as_deref(),
        Some(parent.deck_id.as_str())
    );
    assert_eq!(
        pick(&rows, &other.deck_id).subtree,
        CountTriple {
            new: 1,
            learning: 0,
            due: 0
        }
    );

    // The rollup agrees with the study queue's own counts for that subtree.
    let reply = serde_json::to_value(
        service::study_next(state, Some(&parent.deck_id))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reply["counts"]["new"], 5);
    assert_eq!(reply["counts"]["learning"], 1);
    assert_eq!(reply["counts"]["review"], 1);
}

async fn answering_a_new_card_uses_up_the_daily_limit(pool: &DbPool, state: &AppState) {
    let deck = seed(pool, 3, 2, 50).await;
    let before = service::deck_counts(state).await.unwrap();
    assert_eq!(pick(&before, &deck.deck_id).own.new, 2);

    let card = deck.card_ids[0].clone();
    service::study_answer(
        state,
        srep_study::validation::AnswerBody {
            card_id: Uuid::parse_str(&card).unwrap(),
            rating: 3,
            reps: 0,
            elapsed_ms: 1000,
        },
    )
    .await
    .unwrap();

    // One new card was studied today, so 1 of the 2 daily slots remains even
    // though 2 new cards are still unseen.
    let after = service::deck_counts(state).await.unwrap();
    assert_eq!(pick(&after, &deck.deck_id).own.new, 1);
}

async fn archived_decks_are_left_out(pool: &DbPool, state: &AppState) {
    let parent = seed(pool, 1, 20, 50).await;
    let child = seed(pool, 2, 20, 50).await;
    reparent(pool, &child.deck_id, &parent.deck_id).await;
    archive(pool, &child.deck_id).await;

    let rows = service::deck_counts(state).await.unwrap();
    assert!(rows.iter().all(|row| row.id != child.deck_id));
    assert_eq!(pick(&rows, &parent.deck_id).subtree.new, 1);
}

async fn trashed_notes_do_not_count(pool: &DbPool, state: &AppState) {
    let deck = seed(pool, 3, 20, 50).await;
    execute(
        pool,
        match pool.dialect() {
            "sqlite" => "UPDATE note SET deleted_at = ? WHERE id = ?",
            _ => "UPDATE note SET deleted_at = $1 WHERE id = $2",
        },
        vec![Arg::I64(now_ms()), Arg::Text(deck.note_id.clone())],
    )
    .await;

    let rows = service::deck_counts(state).await.unwrap();
    assert_eq!(pick(&rows, &deck.deck_id).own, CountTriple::default());
}

// One test function: parallel tests would race on migrating a shared
// Postgres database (same approach as `pack_gate`).
#[tokio::test]
async fn deck_counts_gate() {
    let (pool, dir) = test_pool().await;
    let state = app_state(&pool, dir.path().join("media"));
    counts_roll_up_and_respect_the_new_card_limit(&pool, &state).await;
    answering_a_new_card_uses_up_the_daily_limit(&pool, &state).await;
    archived_decks_are_left_out(&pool, &state).await;
    trashed_notes_do_not_count(&pool, &state).await;
    purge(&pool).await;
}
