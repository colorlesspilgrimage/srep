//! Newer Anki package layout (schema 18, zstd, protobuf). The fixture is built
//! from the documented layout, not exported by a real Anki, so this guards the
//! decoder paths but is not proof of compatibility with every Anki release.

mod common;

use std::io::Write;

use axum::http::StatusCode;
use common::*;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use srep_import::collection::read_collection;

fn varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

fn pb_bytes(field: u32, data: &[u8]) -> Vec<u8> {
    let mut out = varint(u64::from(field) << 3 | 2);
    out.extend(varint(data.len() as u64));
    out.extend_from_slice(data);
    out
}

fn pb_varint(field: u32, v: u64) -> Vec<u8> {
    let mut out = varint(u64::from(field) << 3);
    out.extend(varint(v));
    out
}

fn zstd(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}

async fn build() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.db");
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
        "CREATE TABLE notetypes (id integer primary key, name text, mtime_secs integer, usn integer, config blob)",
        "CREATE TABLE fields (ntid integer, ord integer, name text, config blob)",
        "CREATE TABLE templates (ntid integer, ord integer, name text, mtime_secs integer, usn integer, config blob)",
        "CREATE TABLE decks (id integer primary key, name text, mtime_secs integer, usn integer, common blob, kind blob)",
        "CREATE TABLE notes (id integer primary key, guid text, mid integer, mod integer, usn integer, tags text, flds text, sfld integer, csum integer, flags integer, data text)",
        "CREATE TABLE cards (id integer primary key, nid integer, did integer, ord integer, mod integer, usn integer, type integer, queue integer, due integer, ivl integer, factor integer, reps integer, lapses integer, left integer, odue integer, odid integer, flags integer, data text)",
        "CREATE TABLE revlog (id integer primary key, cid integer, usn integer, ease integer, ivl integer, lastIvl integer, factor integer, time integer, type integer)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO col VALUES (1,1700000000,0,0,18,0,0,0,'','','','','')")
        .execute(&pool)
        .await
        .unwrap();
    // Notetype config: kind(1)=0, sort_field_idx(2)=0, css(3).
    let nt_cfg = [
        pb_varint(1, 0),
        pb_varint(2, 0),
        pb_bytes(3, b".card{color:red}"),
    ]
    .concat();
    sqlx::query("INSERT INTO notetypes VALUES (10,'Vocab',0,0,?)")
        .bind(nt_cfg)
        .execute(&pool)
        .await
        .unwrap();
    for (ord, name) in [(0, "Word"), (1, "Meaning")] {
        sqlx::query("INSERT INTO fields VALUES (10,?,?,x'')")
            .bind(ord)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
    }
    let tpl_cfg = [
        pb_bytes(1, b"{{Word}}"),
        pb_bytes(2, b"{{FrontSide}}<hr>{{Meaning}}"),
    ]
    .concat();
    sqlx::query("INSERT INTO templates VALUES (10,0,'Card 1',0,0,?)")
        .bind(tpl_cfg)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO decks VALUES (1,'Default',0,0,x'',x'')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO decks VALUES (5,'Words\u{1f}New',0,0,x'',x'')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO notes VALUES (1700000000123,'g21b',10,1700000000,-1,' tagx ',?,'',0,0,'')",
    )
    .bind("hola\u{1f}hello <img src=\"pic.png\">")
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO cards VALUES (1,1700000000123,5,0,0,-1,0,0,1,0,2500,0,0,0,0,0,0,'')")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let media_pb = pb_bytes(1, &pb_bytes(1, b"pic.png"));
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("meta", o).unwrap();
        zip.write_all(&pb_varint(1, 3)).unwrap();
        zip.start_file("collection.anki21b", o).unwrap();
        zip.write_all(&zstd(&std::fs::read(&path).unwrap()))
            .unwrap();
        zip.start_file("media", o).unwrap();
        zip.write_all(&zstd(&media_pb)).unwrap();
        zip.start_file("0", o).unwrap();
        zip.write_all(&zstd(PNG)).unwrap();
        zip.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn zstd_schema18_package_imports() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    let dry = post_bytes(&router, "/api/import/dry-run", build().await).await;
    assert_eq!(
        dry.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&dry.body)
    );
    let report = dry.json()["report"].clone();
    assert_eq!(report["wouldImport"]["notes"], 1);
    assert_eq!(report["wouldImport"]["cards"], 1);
    assert_eq!(report["wouldImport"]["media"], 1);
    let applied = apply(&router, report["importToken"].as_str().unwrap()).await;
    assert_eq!(
        applied.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&applied.body)
    );

    let col = read_collection(&env.pool, None).await.unwrap();
    assert!(col.decks.iter().any(|d| d.path == "Words::New"));
    let note = &col.notes[0];
    assert_eq!(note.tags, vec!["tagx"]);
    assert!(
        note.note.fields[1].contains("{{media:"),
        "{:?}",
        note.note.fields
    );
    let nt = col
        .note_types
        .iter()
        .find(|t| t.id == note.note.note_type_id)
        .unwrap();
    assert_eq!(nt.name, "Vocab");
    assert_eq!(nt.templates[0].front_tpl, "{{Word}}");
    assert_eq!(nt.templates[0].back_tpl, "{{Word}}<hr>{{Meaning}}");
}

#[tokio::test]
async fn corrupt_collections_are_rejected_not_panicked() {
    let _g = LOCK.lock().await;
    let env = setup(50 * 1024 * 1024).await;
    let router = app(&env.state);
    for (name, data) in [
        ("collection.anki2", b"this is not sqlite".to_vec()),
        ("collection.anki21b", b"not zstd either".to_vec()),
    ] {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&data).unwrap();
            zip.finish().unwrap();
        }
        let r = post_bytes(&router, "/api/import/dry-run", buf.into_inner()).await;
        assert!(
            r.status.is_client_error() || r.status == StatusCode::UNPROCESSABLE_ENTITY,
            "{name}: {} {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        );
    }
}
