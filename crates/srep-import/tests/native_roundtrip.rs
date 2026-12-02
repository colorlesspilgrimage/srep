mod common;

use axum::http::StatusCode;
use common::*;
use sha2::{Digest, Sha256};
use srep_domain::builtin::{BASIC_CARD_ID, BASIC_ID, DEFAULT_PRESET_ID};
use srep_domain::types::{CardRow, DeckRow, MediaRow, NoteRow, PresetRow};
use srep_import::collection::{
    apply_collection, read_collection, ApplyOptions, Collection, MediaSource, NoteEntry,
    ReviewEntry,
};
use std::collections::HashMap;

struct MapMedia(HashMap<String, Vec<u8>>);

impl MediaSource for MapMedia {
    fn load(&mut self, row: &MediaRow) -> anyhow::Result<Vec<u8>> {
        self.0
            .get(&row.sha256)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing"))
    }
}

fn uuid(n: u32) -> String {
    format!("11111111-1111-4111-8111-{n:012}")
}

fn sample() -> (Collection, MapMedia, String) {
    let sha = hex::encode(Sha256::digest(PNG));
    let preset = PresetRow {
        id: uuid(1),
        name: "Hard mode".into(),
        new_per_day: 5,
        reviews_per_day: 50,
        desired_retention: 0.95,
        learning_steps: vec![1, 5, 15],
        relearning_steps: vec![10],
        max_interval: 365,
        fsrs_params: None,
        bury_siblings: true,
        new_order: "random".into(),
    };
    let decks = vec![
        DeckRow {
            id: uuid(10),
            parent_id: None,
            name: "Lang".into(),
            path: "Lang".into(),
            preset_id: DEFAULT_PRESET_ID.into(),
            description: "top".into(),
            archived_at: None,
        },
        DeckRow {
            id: uuid(11),
            parent_id: Some(uuid(10)),
            name: "Japanese".into(),
            path: "Lang::Japanese".into(),
            preset_id: preset.id.clone(),
            description: String::new(),
            archived_at: None,
        },
    ];
    let note = |n: u32, front: &str, back: &str| NoteEntry {
        note: NoteRow {
            id: uuid(100 + n),
            note_type_id: BASIC_ID.into(),
            guid: format!("guid-{n}"),
            fields: vec![front.into(), back.into()],
            created_at: 1_700_000_000_000 + i64::from(n),
            updated_at: 1_700_000_000_500 + i64::from(n),
            checksum: format!("sum{n}"),
            deleted_at: if n == 3 {
                Some(1_700_000_001_000)
            } else {
                None
            },
        },
        tags: vec!["animals".into(), format!("n{n}")],
    };
    let card = |n: u32, state: &str, sched: &str, pos: i32| CardRow {
        id: uuid(200 + n),
        note_id: uuid(100 + n),
        template_id: BASIC_CARD_ID.into(),
        ordinal: 0,
        deck_id: Some(uuid(11)),
        state: state.into(),
        due: 1_700_100_000_000 + i64::from(n),
        stability: 12.5,
        difficulty: 4.25,
        last_review: Some(1_700_000_050_000),
        reps: 4,
        lapses: 1,
        position: pos,
        buried_until: None,
        flags: 2,
        sched_state: sched.into(),
        learning_step: 0,
    };
    let review = |n: u32, at: i64, rating: i64| ReviewEntry {
        id: uuid(300 + n),
        card_id: uuid(201),
        reviewed_at: at,
        rating,
        state_before: "review".into(),
        due_before: 1_700_000_000_000,
        stability_before: 3.5,
        difficulty_before: 5.5,
        last_review_before: Some(1_699_000_000_000),
        reps_before: 2,
        lapses_before: 0,
        step_before: 0,
        elapsed_ms: 4321,
        interval_after: 14_400,
        buried_sibling_ids: vec![uuid(202)],
    };
    let col = Collection {
        presets: vec![preset],
        note_types: vec![],
        decks,
        notes: vec![
            note(1, &format!("犬 {{{{media:{sha}}}}}"), "dog <b>woof</b>"),
            note(2, "猫", "cat"),
            note(3, "trashed", "note"),
        ],
        cards: vec![
            card(1, "review", "review", 0),
            card(2, "suspended", "review", 1),
            card(3, "new", "new", 2),
        ],
        reviews: vec![
            review(1, 1_700_000_010_000, 3),
            review(2, 1_700_000_020_000, 1),
        ],
        media: vec![MediaRow {
            id: uuid(400),
            sha256: sha.clone(),
            mime: "image/png".into(),
            size: PNG.len() as i64,
            original_name: "dog.png".into(),
        }],
    };
    let mut files = HashMap::new();
    files.insert(sha.clone(), PNG.to_vec());
    (col, MapMedia(files), sha)
}

async fn seed(env: &Env) -> String {
    let (col, mut media, sha) = sample();
    let stats = apply_collection(
        &env.pool,
        &env.config.media_dir,
        &col,
        &mut media,
        ApplyOptions {
            dry_run: false,
            history: true,
            allow_svg: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(stats.notes, 3);
    assert_eq!(stats.cards, 3);
    assert_eq!(stats.reviews, 2);
    assert_eq!(stats.media, 1);
    sha
}

fn normalise(col: &Collection) -> serde_json::Value {
    let mut v = serde_json::to_value(col).unwrap();
    // Media size/name/mime round-trip; ids of media rows are regenerated.
    for m in v["media"].as_array_mut().unwrap() {
        m.as_object_mut().unwrap().remove("id");
    }
    v
}

#[tokio::test]
async fn native_export_import_round_trips_into_an_empty_instance() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    let sha = seed(&env).await;
    let before = read_collection(&env.pool, None).await.unwrap();

    let export = get(&router, "/api/export?format=native").await;
    assert_eq!(export.status, StatusCode::OK);
    assert_eq!(
        export.headers["content-type"].to_str().unwrap(),
        "application/zip"
    );
    assert!(export.body.starts_with(b"PK"));
    assert!(export.body.len() > 200, "export must not be a stub");

    // Empty instance: wipe content and media files.
    wipe(&env.pool).await;
    std::fs::remove_dir_all(&env.config.media_dir).ok();
    assert_eq!(count(&env.pool, "note").await, 0);

    // Dry run reports exact counts and changes nothing.
    let dry = post_bytes(&router, "/api/import/dry-run", export.body.clone()).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let report = dry.json()["report"].clone();
    assert_eq!(report["format"], "native");
    assert_eq!(report["wouldImport"]["notes"], 3);
    assert_eq!(report["wouldImport"]["cards"], 3);
    assert_eq!(report["wouldImport"]["reviews"], 2);
    assert_eq!(report["wouldImport"]["media"], 1);
    assert_eq!(report["wouldImport"]["decks"], 2);
    assert_eq!(report["wouldImport"]["presets"], 1);
    assert_eq!(count(&env.pool, "note").await, 0, "dry run must roll back");
    assert!(!env.config.media_dir.join(&sha[..2]).join(&sha).exists());

    let token = report["importToken"].as_str().unwrap().to_string();
    let applied = apply(&router, &token).await;
    assert_eq!(
        applied.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&applied.body)
    );
    assert_eq!(applied.json()["ok"], true);
    assert_eq!(applied.json()["imported"]["notes"], 3);

    let after = read_collection(&env.pool, None).await.unwrap();
    assert_eq!(normalise(&before), normalise(&after));
    assert_eq!(
        std::fs::read(env.config.media_dir.join(&sha[..2]).join(&sha)).unwrap(),
        PNG
    );

    // Tokens are single use.
    let again = apply(&router, &token).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reimporting_the_same_archive_adds_nothing() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    seed(&env).await;
    let export = get(&router, "/api/export").await;
    assert_eq!(export.status, StatusCode::OK);

    let dry = post_bytes(&router, "/api/import/dry-run", export.body.clone()).await;
    let report = dry.json()["report"].clone();
    assert_eq!(report["wouldImport"]["notes"], 0);
    assert_eq!(report["wouldImport"]["cards"], 0);
    let kinds: Vec<_> = report["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"duplicate_notes".to_string()), "{kinds:?}");

    let token = report["importToken"].as_str().unwrap();
    let applied = apply(&router, token).await;
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(count(&env.pool, "note").await, 3);
    assert_eq!(count(&env.pool, "card").await, 3);
    assert_eq!(count(&env.pool, "review_log").await, 2);
}

#[tokio::test]
async fn deck_filtered_native_export_only_contains_that_subtree() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    seed(&env).await;
    // Notes in a second deck that must not appear in the filtered export.
    let mut extra = Collection {
        decks: vec![DeckRow {
            id: uuid(12),
            parent_id: None,
            name: "Other".into(),
            path: "Other".into(),
            preset_id: DEFAULT_PRESET_ID.into(),
            description: String::new(),
            archived_at: None,
        }],
        notes: vec![NoteEntry {
            note: NoteRow {
                id: uuid(150),
                note_type_id: BASIC_ID.into(),
                guid: "other-guid".into(),
                fields: vec!["x".into(), "y".into()],
                created_at: 1,
                updated_at: 1,
                checksum: "c".into(),
                deleted_at: None,
            },
            tags: vec![],
        }],
        ..Default::default()
    };
    extra.cards = vec![CardRow {
        id: uuid(250),
        note_id: uuid(150),
        template_id: BASIC_CARD_ID.into(),
        ordinal: 0,
        deck_id: Some(uuid(12)),
        state: "new".into(),
        due: 1,
        stability: 0.0,
        difficulty: 0.0,
        last_review: None,
        reps: 0,
        lapses: 0,
        position: 0,
        buried_until: None,
        flags: 0,
        sched_state: "new".into(),
        learning_step: 0,
    }];
    apply_collection(
        &env.pool,
        &env.config.media_dir,
        &extra,
        &mut MapMedia(HashMap::new()),
        ApplyOptions {
            dry_run: false,
            history: false,
            allow_svg: false,
        },
    )
    .await
    .unwrap();

    let filtered = read_collection(&env.pool, Some(&uuid(11))).await.unwrap();
    assert_eq!(filtered.cards.len(), 3);
    assert!(filtered.notes.iter().all(|n| n.note.guid != "other-guid"));
    assert!(
        filtered.decks.iter().any(|d| d.path == "Lang"),
        "ancestors kept"
    );
    assert!(!filtered.decks.iter().any(|d| d.path == "Other"));

    let reply = get(
        &router,
        &format!("/api/export?format=csv&deck_id={}", uuid(11)),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let csv = String::from_utf8(reply.body).unwrap();
    assert!(
        csv.contains("guid-1") && !csv.contains("other-guid"),
        "{csv}"
    );
    assert!(
        !csv.contains("trashed"),
        "trashed notes are not exported as text"
    );

    let missing = get(
        &router,
        &format!("/api/export?format=csv&deck_id={}", uuid(999)),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_inputs_are_rejected_with_clear_errors() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    seed(&env).await;

    // Not a known format.
    let r = post_bytes(&router, "/api/import/dry-run", b"PKxxnotazip".to_vec()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "unknown_format");

    // Empty body.
    let r = post_bytes(&router, "/api/import/dry-run", vec![]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Unknown explicit format.
    let r = call(
        &router,
        axum::http::Method::POST,
        "/api/import/dry-run?format=docx",
        None,
        b"a,b".to_vec(),
        false,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Bad export format.
    let r = get(&router, "/api/export?format=pdf").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "bad_format");

    // A zip that claims to be native but has a wrong manifest.
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", o).unwrap();
        std::io::Write::write_all(&mut zip, br#"{"format":"other","version":1}"#).unwrap();
        zip.finish().unwrap();
    }
    let r = call(
        &router,
        axum::http::Method::POST,
        "/api/import/dry-run?format=native",
        None,
        buf.into_inner(),
        false,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "unknown_format");

    // A native archive with a dangling reference.
    let good = get(&router, "/api/export").await.body;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(good)).unwrap();
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut out);
        for i in 0..archive.len() {
            let mut f = archive.by_index(i).unwrap();
            let name = f.name().to_string();
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut f, &mut data).unwrap();
            if name == "cards.json" {
                let mut cards: Vec<serde_json::Value> = serde_json::from_slice(&data).unwrap();
                cards[0]["noteId"] = "00000000-0000-4000-8000-00000000dead".into();
                data = serde_json::to_vec(&cards).unwrap();
            }
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut w, &data).unwrap();
        }
        w.finish().unwrap();
    }
    let r = post_bytes(&router, "/api/import/dry-run", out.into_inner()).await;
    assert_eq!(
        r.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["error"], "invalid_archive");

    // Unknown apply token.
    let r = apply(&router, "does-not-exist").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn oversized_uploads_are_rejected() {
    let _g = LOCK.lock().await;
    let env = setup(1024).await;
    let router = app(&env.state);
    let r = post_bytes(&router, "/api/import/dry-run", vec![b'a'; 4096]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(r.json()["error"], "payload_too_large");
    // Chunked bodies (no content-length) are bounded too.
    let big = vec![b'a'; 1024 * 1024];
    let r = post_bytes(&router, "/api/import/dry-run", big).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn endpoints_require_authentication() {
    let _g = LOCK.lock().await;
    let env = setup(1024 * 1024).await;
    let router = app(&env.state);
    let r = call(
        &router,
        axum::http::Method::GET,
        "/api/export",
        None,
        vec![],
        true,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = call(
        &router,
        axum::http::Method::POST,
        "/api/import/dry-run",
        None,
        b"PKxx".to_vec(),
        true,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = call(
        &router,
        axum::http::Method::POST,
        "/api/import/apply",
        Some("application/json"),
        br#"{"importToken":"x"}"#.to_vec(),
        true,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}
