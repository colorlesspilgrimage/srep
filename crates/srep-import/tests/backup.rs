mod common;

use std::io::Write;

use common::*;
use sha2::{Digest, Sha256};
use srep_config::DatabaseConfig;
use srep_import::backup::{backup_sqlite, restore_sqlite};

#[tokio::test]
async fn backup_includes_media_and_restores_into_a_fresh_instance() {
    let _g = LOCK.lock().await;
    let env = setup(1024 * 1024).await;
    if is_postgres() {
        // Postgres must fail loudly, never write a partial backup.
        let out = env.dir.path().join("pg.zip");
        let err = backup_sqlite(&env.config, &out)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("pg_dump"), "{err}");
        let err = restore_sqlite(&env.config, &out)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("pg_dump"), "{err}");
        assert!(!out.exists());
        return;
    }

    // Data + a media file.
    let sha = hex::encode(Sha256::digest(PNG));
    srep_domain::media_fs::write_media(&env.config.media_dir, &sha, PNG)
        .await
        .unwrap();
    let mut tx = srep_import::sql::AnyTx::begin(&env.pool, false)
        .await
        .unwrap();
    tx.exec(
        "INSERT INTO media (id, sha256, mime, size, original_name) VALUES (?,?,?,?,?)",
        &[
            text("m1"),
            text(&sha),
            text("image/png"),
            srep_import::sql::Val::Int(PNG.len() as i64),
            text("a.png"),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let out = env.dir.path().join("out").join("backup.zip");
    backup_sqlite(&env.config, &out).await.unwrap();
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
    let names: Vec<String> = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().name().to_string())
        .collect();
    assert!(names.contains(&"collection.db".to_string()), "{names:?}");
    assert!(names.contains(&"manifest.json".to_string()));
    assert!(
        names.contains(&format!("media/{}/{sha}", &sha[..2])),
        "{names:?}"
    );
    let manifest: serde_json::Value =
        serde_json::from_reader(zip.by_name("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest["includesMedia"], true);
    assert_eq!(manifest["mediaFiles"], 1);

    // Restore into a different location.
    let fresh = tempfile::tempdir().unwrap();
    let mut config = env.config.clone();
    config.database = DatabaseConfig::Sqlite {
        path: fresh.path().join("restored.db"),
    };
    config.media_dir = fresh.path().join("media");
    // Stale WAL files must not survive a restore.
    std::fs::write(fresh.path().join("restored.db-wal"), b"stale").unwrap();
    restore_sqlite(&config, &out).await.unwrap();
    assert!(!fresh.path().join("restored.db-wal").exists());
    assert_eq!(
        std::fs::read(config.media_dir.join(&sha[..2]).join(&sha)).unwrap(),
        PNG
    );
    let pool = srep_db::connect(&config).await.unwrap();
    let mut tx = srep_import::sql::AnyTx::begin(&pool, true).await.unwrap();
    let rows = tx
        .fetch("SELECT COUNT(*) AS n FROM media", &[])
        .await
        .unwrap();
    assert_eq!(rows[0].i("n").unwrap(), 1);
}

#[tokio::test]
async fn restore_rejects_bad_archives_without_touching_the_database() {
    let _g = LOCK.lock().await;
    let env = setup(1024 * 1024).await;
    if is_postgres() {
        return;
    }
    let dbfile = match &env.config.database {
        DatabaseConfig::Sqlite { path } => path.clone(),
        _ => unreachable!(),
    };
    let before = std::fs::read(&dbfile).unwrap();

    let make = |entries: &[(&str, Vec<u8>)]| {
        let path = env.dir.path().join(format!("bad{}.zip", entries.len()));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, data) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        path
    };
    // No database.
    let p = make(&[("manifest.json", b"{}".to_vec())]);
    assert!(restore_sqlite(&env.config, &p).await.is_err());
    // Not a SQLite file.
    let p = make(&[(
        "collection.db",
        b"hello world, definitely not sqlite".to_vec(),
    )]);
    assert!(restore_sqlite(&env.config, &p).await.is_err());
    // Path traversal in a media entry.
    let mut db = b"SQLite format 3\0".to_vec();
    db.extend_from_slice(&[0u8; 100]);
    let p = make(&[("collection.db", db), ("media/../../evil", b"x".to_vec())]);
    let err = restore_sqlite(&env.config, &p)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("unexpected media entry"), "{err}");
    assert_eq!(
        std::fs::read(&dbfile).unwrap(),
        before,
        "db must be untouched"
    );
}
