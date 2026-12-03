mod common;

use std::io::Write;

use axum::http::{Method, StatusCode};
use axum::Router;
use common::*;
use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use srep_import::collection::read_collection;

const CRT: i64 = 1_700_000_000;

/// Hand-built legacy Anki collection (schema 11), independent of our exporter.
async fn build_apkg() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("collection.anki2");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete),
        )
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE col (id integer primary key, crt integer, mod integer, scm integer, ver integer, dty integer, usn integer, ls integer, conf text, models text, decks text, dconf text, tags text)",
        "CREATE TABLE notes (id integer primary key, guid text, mid integer, mod integer, usn integer, tags text, flds text, sfld integer, csum integer, flags integer, data text)",
        "CREATE TABLE cards (id integer primary key, nid integer, did integer, ord integer, mod integer, usn integer, type integer, queue integer, due integer, ivl integer, factor integer, reps integer, lapses integer, left integer, odue integer, odid integer, flags integer, data text)",
        "CREATE TABLE revlog (id integer primary key, cid integer, usn integer, ease integer, ivl integer, lastIvl integer, factor integer, time integer, type integer)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    let models = json!({
        "1001": {
            "id": 1001, "name": "Basic", "type": 0, "sortf": 0, "css": ".card{}",
            "flds": [{"name":"Front","ord":0},{"name":"Back","ord":1}],
            "tmpls": [{"name":"Card 1","ord":0,"qfmt":"{{Front}}",
                       "afmt":"{{FrontSide}}<hr id=answer>{{Back}}<script>alert(1)</script>"}]
        },
        "1002": {
            "id": 1002, "name": "Cloze", "type": 1, "sortf": 0, "css": "",
            "flds": [{"name":"Text","ord":0},{"name":"Back Extra","ord":1}],
            "tmpls": [{"name":"Cloze","ord":0,"qfmt":"{{cloze:Text}}","afmt":"{{cloze:Text}}<br>{{Back Extra}}"}]
        }
    });
    let decks = json!({
        "1": {"id":1,"name":"Default","dyn":0,"conf":1},
        "2": {"id":2,"name":"Lang::Japanese","dyn":0,"conf":7}
    });
    let dconf = json!({
        "1": {"id":1,"name":"Default","new":{"perDay":20,"delays":[1,10]},"rev":{"perDay":200,"maxIvl":36500},"lapse":{"delays":[10]}},
        "7": {"id":7,"name":"Kanji","new":{"perDay":7,"delays":[2,20],"order":0},"rev":{"perDay":70,"maxIvl":365},"lapse":{"delays":[15]}}
    });
    sqlx::query("INSERT INTO col VALUES (1,?,?,?,11,0,0,0,'{}',?,?,?,'{}')")
        .bind(CRT)
        .bind(0)
        .bind(0)
        .bind(models.to_string())
        .bind(decks.to_string())
        .bind(dconf.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let note = |id: i64, guid: &str, mid: i64, tags: &str, flds: &str| {
        let q = sqlx::query("INSERT INTO notes VALUES (?,?,?,1700000000,-1,?,?,'',0,0,'')")
            .bind(id)
            .bind(guid.to_string())
            .bind(mid)
            .bind(tags.to_string())
            .bind(flds.to_string());
        q
    };
    note(
        1_600_000_000_001,
        "g-dog",
        1001,
        " animals jp ",
        "犬<img src=\"dog%20pic.png\">\u{1f}dog [sound:woof.mp3] <img src=\"missing.png\">",
    )
    .execute(&pool)
    .await
    .unwrap();
    note(
        1_600_000_000_002,
        "g-cloze",
        1002,
        "",
        "{{c1::Tokyo}} is in {{c2::Japan}}\u{1f}",
    )
    .execute(&pool)
    .await
    .unwrap();
    // (id, nid, did, ord, type, queue, due, ivl, factor, reps, lapses, left)
    let card = |id: i64, nid: i64, ord: i64, ctype: i64, queue: i64, due: i64, ivl: i64| {
        sqlx::query("INSERT INTO cards VALUES (?,?,2,?,0,-1,?,?,?,?,2500,3,0,0,0,0,1,'')")
            .bind(id)
            .bind(nid)
            .bind(ord)
            .bind(ctype)
            .bind(queue)
            .bind(due)
            .bind(ivl)
    };
    card(1, 1_600_000_000_001, 0, 2, 2, 100, 10)
        .execute(&pool)
        .await
        .unwrap();
    card(2, 1_600_000_000_002, 0, 0, 0, 5, 0)
        .execute(&pool)
        .await
        .unwrap();
    card(3, 1_600_000_000_002, 1, 0, -1, 6, 0)
        .execute(&pool)
        .await
        .unwrap();
    for (id, ease) in [
        (1_699_000_000_000_i64, 3),
        (1_699_100_000_000, 3),
        (1_699_900_000_000, 4),
    ] {
        sqlx::query("INSERT INTO revlog VALUES (?,1,-1,?,10,5,2500,4000,1)")
            .bind(id)
            .bind(ease)
            .execute(&pool)
            .await
            .unwrap();
    }
    // Manual reschedule entry (ease 0) must be skipped with a warning.
    sqlx::query("INSERT INTO revlog VALUES (1699950000000,1,-1,0,10,5,2500,0,4)")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("collection.anki2", o).unwrap();
        zip.write_all(&std::fs::read(&path).unwrap()).unwrap();
        zip.start_file("media", o).unwrap();
        zip.write_all(br#"{"0":"dog pic.png","1":"woof.mp3","2":"evil.html"}"#)
            .unwrap();
        zip.start_file("0", o).unwrap();
        zip.write_all(PNG).unwrap();
        zip.start_file("1", o).unwrap();
        zip.write_all(b"ID3\x03\x00\x00\x00\x00\x00\x00abc")
            .unwrap();
        zip.start_file("2", o).unwrap();
        zip.write_all(b"<html><script>alert(1)</script></html>")
            .unwrap();
        zip.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn apkg_dry_run_then_apply_imports_everything_consistently() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    let apkg = build_apkg().await;

    let dry = post_bytes(&router, "/api/import/dry-run", apkg).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let report = dry.json()["report"].clone();
    assert_eq!(report["format"], "apkg");
    assert_eq!(report["wouldImport"]["notes"], 2);
    assert_eq!(report["wouldImport"]["cards"], 3);
    assert_eq!(report["wouldImport"]["decks"], 2); // Lang, Lang::Japanese
    assert_eq!(report["wouldImport"]["reviews"], 3);
    assert_eq!(report["wouldImport"]["media"], 2);
    assert_eq!(report["wouldImport"]["presets"], 1); // "Kanji"; Default reuses ours
    assert_eq!(report["wouldImport"]["noteTypes"], 1); // Basic reused, Cloze renamed
    let codes: Vec<String> = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "javascript_removed",
        "media_skipped",
        "reviews_skipped",
        "custom_css_dropped",
    ] {
        assert!(
            codes.contains(&expected.to_string()),
            "{expected} in {codes:?}"
        );
    }
    assert_eq!(count(&env.pool, "note").await, 0, "dry run must not write");

    let token = report["importToken"].as_str().unwrap();
    let applied = apply(&router, token).await;
    assert_eq!(
        applied.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&applied.body)
    );

    let col = read_collection(&env.pool, None).await.unwrap();
    assert_eq!(col.notes.len(), 2);
    assert_eq!(col.cards.len(), 3);
    let paths: Vec<_> = col.decks.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, vec!["Lang", "Lang::Japanese"]);
    let japanese = col
        .decks
        .iter()
        .find(|d| d.path == "Lang::Japanese")
        .unwrap();
    assert_eq!(japanese.parent_id.as_ref(), Some(&col.decks[0].id));
    let kanji = col.presets.iter().find(|p| p.name == "Kanji").unwrap();
    assert_eq!(japanese.preset_id, kanji.id);
    assert_eq!(kanji.new_per_day, 7);
    assert_eq!(kanji.learning_steps, vec![2, 20]);
    assert_eq!(kanji.new_order, "random");

    let dog = col.notes.iter().find(|n| n.note.guid == "g-dog").unwrap();
    assert_eq!(dog.tags, vec!["animals", "jp"]);
    assert_eq!(dog.note.created_at, 1_600_000_000_001);
    let png_sha = col
        .media
        .iter()
        .find(|m| m.mime == "image/png")
        .unwrap()
        .sha256
        .clone();
    assert!(
        dog.note.fields[0].contains(&format!("src=\"{{{{media:{png_sha}}}}}\"")),
        "{:?}",
        dog.note.fields
    );
    assert!(
        dog.note.fields[1].contains("[sound:{{media:"),
        "{:?}",
        dog.note.fields
    );
    assert!(
        dog.note.fields[1].contains("missing.png"),
        "unresolved refs are left alone"
    );
    assert!(col.media.iter().all(|m| m.mime != "text/html"));
    assert!(env
        .config
        .media_dir
        .join(&png_sha[..2])
        .join(&png_sha)
        .exists());

    // Note types: Basic reused, Cloze imported under a new name.
    let cloze_note = col.notes.iter().find(|n| n.note.guid == "g-cloze").unwrap();
    let nt = col
        .note_types
        .iter()
        .find(|t| t.id == cloze_note.note.note_type_id)
        .unwrap();
    assert_eq!(nt.name, "Cloze (imported)");
    assert_eq!(nt.fields, vec!["Text", "Back Extra"]);
    let basic = col
        .note_types
        .iter()
        .find(|t| t.id == dog.note.note_type_id)
        .unwrap();
    assert_eq!(basic.name, "Basic");

    // Cards: review state converted, cloze ordinals preserved, suspended mapped.
    let review_card = col.cards.iter().find(|c| c.note_id == dog.note.id).unwrap();
    assert_eq!(review_card.sched_state, "review");
    assert_eq!(review_card.reps, 3);
    assert!(review_card.stability > 0.0);
    let mut ordinals: Vec<_> = col
        .cards
        .iter()
        .filter(|c| c.note_id == cloze_note.note.id)
        .map(|c| (c.ordinal, c.state.clone()))
        .collect();
    ordinals.sort();
    assert_eq!(
        ordinals,
        vec![(0, "new".to_string()), (1, "suspended".to_string())]
    );

    // History imported, ordered, and replaying it reproduces the cached card state.
    assert_eq!(col.reviews.len(), 3);
    assert!(col
        .reviews
        .windows(2)
        .all(|w| w[0].reviewed_at < w[1].reviewed_at));
    let verify = srep_study::service::study_verify(&env.state).await.unwrap();
    assert!(verify.mismatches.is_empty(), "{:?}", verify.mismatches);
    assert!(
        verify.chain_mismatches.is_empty(),
        "{:?}",
        verify.chain_mismatches
    );

    // Importing again is idempotent (notes are matched by GUID).
    let again = post_bytes(&router, "/api/import/dry-run", build_apkg().await).await;
    let r2 = again.json()["report"].clone();
    assert_eq!(r2["wouldImport"]["notes"], 0);
    assert_eq!(r2["wouldImport"]["cards"], 0);
    assert_eq!(r2["wouldImport"]["decks"], 0);
}

#[tokio::test]
async fn apkg_history_can_be_left_out() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    let dry = call(
        &router,
        Method::POST,
        "/api/import/dry-run?history=false",
        Some("application/octet-stream"),
        build_apkg().await,
        false,
    )
    .await;
    let report = dry.json()["report"].clone();
    assert_eq!(report["wouldImport"]["reviews"], 0);
    let applied = apply(&router, report["importToken"].as_str().unwrap()).await;
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(count(&env.pool, "review_log").await, 0);
    assert_eq!(count(&env.pool, "card").await, 3);
}

#[tokio::test]
async fn apkg_export_reimports_through_our_importer() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    // Start from the hand-built deck so the export has history and media.
    let dry = post_bytes(&router, "/api/import/dry-run", build_apkg().await).await;
    apply(
        &router,
        dry.json()["report"]["importToken"].as_str().unwrap(),
    )
    .await;
    let before = read_collection(&env.pool, None).await.unwrap();

    let export = get(&router, "/api/export?format=apkg").await;
    assert_eq!(export.status, StatusCode::OK);
    assert!(export.body.starts_with(b"PK") && export.body.len() > 500);
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(export.body.clone())).unwrap();
    assert!(zip.by_name("collection.anki2").is_ok());
    assert!(zip.by_name("media").is_ok());

    wipe(&env.pool).await;
    std::fs::remove_dir_all(&env.config.media_dir).ok();
    let dry = post_bytes(&router, "/api/import/dry-run", export.body).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    assert_eq!(dry.json()["report"]["format"], "apkg");
    let applied = apply(
        &router,
        dry.json()["report"]["importToken"].as_str().unwrap(),
    )
    .await;
    assert_eq!(applied.status, StatusCode::OK);

    let after = read_collection(&env.pool, None).await.unwrap();
    let key = |c: &srep_import::collection::Collection| {
        let mut v: Vec<_> = c
            .notes
            .iter()
            .map(|n| (n.note.guid.clone(), n.note.fields.clone(), n.tags.clone()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(key(&before), key(&after));
    assert_eq!(before.cards.len(), after.cards.len());
    assert_eq!(before.reviews.len(), after.reviews.len());
    assert_eq!(
        before
            .decks
            .iter()
            .map(|d| d.path.clone())
            .collect::<Vec<_>>(),
        after
            .decks
            .iter()
            .map(|d| d.path.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(before.media.len(), after.media.len());
}

#[tokio::test]
async fn csv_import_maps_columns_skips_duplicates_and_round_trips_export() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);

    // A deck to import into, via native-style insert.
    let dry = post_bytes(&router, "/api/import/dry-run", build_apkg().await).await;
    apply(
        &router,
        dry.json()["report"]["importToken"].as_str().unwrap(),
    )
    .await;
    let col = read_collection(&env.pool, None).await.unwrap();
    let deck = col
        .decks
        .iter()
        .find(|d| d.path == "Lang::Japanese")
        .unwrap()
        .clone();

    let csv =
        "Front,Back,Tags,Extra\n猫,cat,\"a b\",x\n\"犬, dog\",\"two\nlines\",c,y\n猫,dup,,\n,,,\n";
    let uri = format!("/api/import/dry-run?format=csv&deckId={}", deck.id);
    let dry = post_bytes(&router, &uri, csv.as_bytes().to_vec()).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let report = dry.json()["report"].clone();
    assert_eq!(report["format"], "csv");
    assert_eq!(report["wouldImport"]["notes"], 2);
    assert_eq!(report["wouldImport"]["cards"], 2);
    let kinds: Vec<String> = report["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"duplicate_rows".to_string()), "{kinds:?}");
    let codes: Vec<String> = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap().to_string())
        .collect();
    assert!(
        codes.contains(&"empty_rows_skipped".to_string()),
        "{codes:?}"
    );
    let applied = apply(&router, report["importToken"].as_str().unwrap()).await;
    assert_eq!(applied.status, StatusCode::OK);

    let col = read_collection(&env.pool, None).await.unwrap();
    let cat = col.notes.iter().find(|n| n.note.fields[0] == "猫").unwrap();
    assert_eq!(cat.note.fields, vec!["猫", "cat"]);
    assert_eq!(cat.tags, vec!["a", "b"]);
    let dog = col
        .notes
        .iter()
        .find(|n| n.note.fields[0] == "犬, dog")
        .unwrap();
    assert_eq!(dog.note.fields[1], "two\nlines");
    let card = col.cards.iter().find(|c| c.note_id == cat.note.id).unwrap();
    assert_eq!(card.deck_id.as_ref(), Some(&deck.id));
    assert_eq!(card.state, "new");

    // Importing again: everything is now a duplicate.
    let dry = post_bytes(&router, &uri, csv.as_bytes().to_vec()).await;
    assert_eq!(dry.json()["report"]["wouldImport"]["notes"], 0);

    // Explicit mapping, headerless TSV, with a deck column that creates decks.
    let tsv = "front 1\tback 1\tNew::Sub\tt1\nfront 2\tback 2\tNew::Sub\t\n";
    let uri = "/api/import/dry-run?format=tsv&header=false&columns=Front,Back,deck,tags";
    let dry = post_bytes(&router, uri, tsv.as_bytes().to_vec()).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let report = dry.json()["report"].clone();
    assert_eq!(report["wouldImport"]["notes"], 2);
    assert_eq!(report["wouldImport"]["decks"], 2); // New, New::Sub
    apply(&router, report["importToken"].as_str().unwrap()).await;
    assert!(read_collection(&env.pool, None)
        .await
        .unwrap()
        .decks
        .iter()
        .any(|d| d.path == "New::Sub"));

    // Missing deck / unknown column / unknown note type are clear 4xx errors.
    let r = post_bytes(
        &router,
        "/api/import/dry-run?format=csv",
        csv.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "deck_required");
    let r = post_bytes(
        &router,
        &format!(
            "/api/import/dry-run?format=csv&deckId={}&columns=Nope",
            deck.id
        ),
        csv.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "unknown_column");
    let r = post_bytes(
        &router,
        &format!("/api/import/dry-run?format=csv&deckId={}", uuid_like()),
        csv.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = post_bytes(
        &router,
        &format!("/api/import/dry-run?format=csv&deckId={}", deck.id),
        vec![0xff, 0xfe, 0xfd],
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);

    // CSV / TSV / text exports.
    let r = get(
        &router,
        &format!("/api/export?format=csv&deck_id={}", deck.id),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    let body = String::from_utf8(r.body).unwrap();
    assert!(body.starts_with("guid,notetype,deck,tags,"), "{body}");
    assert!(body.contains("\"two\nlines\""), "{body}");
    let r = get(&router, "/api/export?format=tsv").await;
    assert!(String::from_utf8(r.body)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .contains('\t'));
    let r = get(&router, "/api/export?format=text").await;
    let body = String::from_utf8(r.body).unwrap();
    assert!(body.contains("two<br>lines"), "{body}");
}

// --------------------------------------------------------------------------
// Uploads are spooled to disk, not held in memory
// --------------------------------------------------------------------------

fn spooled(env: &Env) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(env.dir.path().join("import-tmp")) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("upload-"))
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

const SPOOL_CSV: &[u8] = b"Front,Back,Deck\nq1,a1,Spool\n";
const SPOOL_URI: &str = "/api/import/dry-run?format=csv&header=true";

#[tokio::test]
async fn oversized_upload_is_refused_and_leaves_no_spool_file() {
    let _g = LOCK.lock().await;
    let env = setup(1024).await;
    let router = app(&env.state);

    // No Content-Length (as a chunked upload): refused once the limit is crossed.
    let r = post_bytes(&router, "/api/import/dry-run", vec![b'a'; 5000]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(r.json()["error"], "payload_too_large");
    assert!(spooled(&env).is_empty(), "{:?}", spooled(&env));

    // A declared length over the limit is refused before reading anything.
    let resp = tower::ServiceExt::oneshot(
        router.clone(),
        axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/import/dry-run")
            .header("content-length", "999999999")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(spooled(&env).is_empty());
}

#[tokio::test]
async fn preview_is_spooled_once_then_apply_and_discard_delete_it() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    let dry = |router: Router| async move {
        call(
            &router,
            Method::POST,
            SPOOL_URI,
            Some("text/csv"),
            SPOOL_CSV.to_vec(),
            false,
        )
        .await
    };
    let r = dry(router.clone()).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let discarded = r.json()["report"]["importToken"]
        .as_str()
        .unwrap()
        .to_string();
    // Exactly one copy of the upload sits on disk between preview and apply.
    assert_eq!(spooled(&env).len(), 1);

    // Discarding deletes it at once; the token is then unusable.
    let r = call(
        &router,
        Method::POST,
        "/api/import/discard",
        Some("application/json"),
        serde_json::to_vec(&json!({ "importToken": discarded })).unwrap(),
        false,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(spooled(&env).is_empty());
    assert_eq!(
        apply(&router, &discarded).await.status,
        StatusCode::NOT_FOUND
    );

    // Apply removes it too.
    let r = dry(router.clone()).await;
    let token = r.json()["report"]["importToken"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(spooled(&env).len(), 1);
    let applied = apply(&router, &token).await;
    assert_eq!(applied.status, StatusCode::OK);
    assert!(spooled(&env).is_empty());
    assert_eq!(count(&env.pool, "note").await, 1);

    // Discard needs a session like the rest of the import API.
    let r = call(
        &router,
        Method::POST,
        "/api/import/discard",
        Some("application/json"),
        serde_json::to_vec(&json!({ "importToken": token })).unwrap(),
        true,
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

/// The built-in preset and note types are created lazily by the library
/// screens, so an import can be the first thing a new server sees.
#[tokio::test]
async fn import_works_before_anything_has_seeded_the_built_ins() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    for sql in [
        "DELETE FROM card_template",
        "DELETE FROM note_type",
        "DELETE FROM deck_preset",
    ] {
        let mut tx = srep_import::sql::AnyTx::begin(&env.pool, false)
            .await
            .unwrap();
        tx.exec(sql, &[]).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(count(&env.pool, "deck_preset").await, 0);

    // An Anki package puts its decks on the default preset...
    let dry = post_bytes(&router, "/api/import/dry-run", build_apkg().await).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let token = dry.json()["report"]["importToken"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = apply(&router, &token).await;
    assert_eq!(
        applied.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&applied.body)
    );
    assert_eq!(count(&env.pool, "note").await, 2);

    // ...and a CSV needs the Basic note type.
    let r = call(
        &router,
        Method::POST,
        SPOOL_URI,
        Some("text/csv"),
        SPOOL_CSV.to_vec(),
        false,
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
}

/// A crash or kill can leave spool files behind; the next start removes the
/// old ones and leaves recent ones (a running import's) alone.
#[tokio::test]
async fn stale_spool_files_are_swept_on_start() {
    let _g = LOCK.lock().await;
    let env = setup(1024).await;
    let dir = env.dir.path().join("import-tmp");
    std::fs::create_dir_all(dir.join("anki-left-over")).unwrap();
    std::fs::write(dir.join("anki-left-over").join("collection.sqlite"), b"x").unwrap();
    std::fs::write(dir.join("upload-left-over"), b"x").unwrap();

    srep_import::sweep_stale_files(std::time::Duration::from_secs(3600));
    assert!(dir.join("upload-left-over").exists(), "recent files stay");

    std::thread::sleep(std::time::Duration::from_millis(20));
    srep_import::sweep_stale_files(std::time::Duration::from_millis(1));
    assert!(!dir.join("upload-left-over").exists());
    assert!(!dir.join("anki-left-over").exists());
}

/// The blocking zip and hash work runs through `block_in_place` on the
/// multi-thread runtime the server uses; the other tests use the
/// current-thread runtime, so cover that path too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apkg_imports_on_the_multi_thread_runtime() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    let dry = post_bytes(&router, "/api/import/dry-run", build_apkg().await).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let token = dry.json()["report"]["importToken"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = apply(&router, &token).await;
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(applied.json()["imported"]["media"], 2);
    assert_eq!(count(&env.pool, "media").await, 2);
    assert!(spooled(&env).is_empty());

    // Imported media can be looked up again (served), on Postgres too, where
    // `media.size` is a 32-bit column.
    let col = read_collection(&env.pool, None).await.unwrap();
    let store = srep_domain::store::DomainStore::new(&env.pool);
    for m in &col.media {
        let row = store
            .get_media_by_sha(&m.sha256)
            .await
            .unwrap()
            .expect("imported media row");
        assert_eq!(row.size, m.size);
        assert_eq!(row.mime, m.mime);
    }
}

fn uuid_like() -> &'static str {
    "00000000-0000-4000-8000-0000000000ff"
}
