//! SQLite backup / restore (`srep backup`, `srep restore`).
//!
//! A backup is a zip with a consistent snapshot of the database
//! (`collection.db`, taken with `VACUUM INTO`), every media file under
//! `media/<xx>/<sha256>`, and a `manifest.json`. Postgres is not supported:
//! both operations fail with an explicit error pointing at `pg_dump`.

use anyhow::{bail, Context, Result};
use srep_config::{Config, DatabaseConfig};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

const POSTGRES_HINT: &str =
    "backup and restore support SQLite only; for Postgres use pg_dump / pg_restore and copy the media directory";

fn media_files(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    for shard in std::fs::read_dir(dir)? {
        let shard = shard?;
        let name = shard.file_name().to_string_lossy().into_owned();
        if name.len() != 2 || !shard.path().is_dir() {
            continue; // skips `tmp/` and anything unexpected
        }
        for f in std::fs::read_dir(shard.path())? {
            let f = f?;
            let sha = f.file_name().to_string_lossy().into_owned();
            if srep_domain::core::media_rules::is_sha256_hex(&sha) && sha.starts_with(&name) {
                out.push((format!("media/{name}/{sha}"), f.path()));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn valid_media_entry(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("media/")?;
    let (shard, sha) = rest.split_once('/')?;
    (shard.len() == 2
        && srep_domain::core::media_rules::is_sha256_hex(sha)
        && sha.starts_with(shard))
    .then_some((shard, sha))
}

pub async fn backup_sqlite(config: &Config, out_path: &Path) -> Result<()> {
    let DatabaseConfig::Sqlite { path } = &config.database else {
        bail!("{POSTGRES_HINT}");
    };
    if let Some(parent) = out_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if !path.exists() {
        bail!("database file {} does not exist", path.display());
    }
    // Consistent snapshot, safe while the server is running (WAL aware).
    let tmp = tempfile::tempdir()?;
    let snapshot = tmp.path().join("collection.db");
    {
        let pool = srep_db::connect(config)
            .await
            .context("open database for backup")?;
        let sqlite = pool.sqlite().context("not a SQLite database")?;
        let target = snapshot.to_string_lossy().replace('\'', "''");
        sqlx::query(&format!("VACUUM INTO '{target}'"))
            .execute(sqlite)
            .await
            .context("snapshot database")?;
        sqlite.close().await;
    }
    let media_dir = config.media_dir.clone();
    let out_path = out_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = std::fs::File::create(&out_path)?;
        let mut zip = ZipWriter::new(file);
        let deflated =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("collection.db", deflated)?;
        std::io::copy(&mut std::fs::File::open(&snapshot)?, &mut zip)?;
        let media = media_files(&media_dir)?;
        for (name, path) in &media {
            zip.start_file(name.as_str(), stored)?;
            std::io::copy(&mut std::fs::File::open(path)?, &mut zip)?;
        }
        zip.start_file("manifest.json", deflated)?;
        zip.write_all(
            serde_json::json!({
                "version": 2,
                "format": "srep-backup",
                "includesMedia": true,
                "mediaFiles": media.len(),
                "createdAt": chrono::Utc::now().timestamp_millis(),
            })
            .to_string()
            .as_bytes(),
        )?;
        zip.finish()?;
        Ok(())
    })
    .await??;
    drop(tmp);
    Ok(())
}

pub async fn restore_sqlite(config: &Config, from_path: &Path) -> Result<()> {
    let DatabaseConfig::Sqlite { path } = &config.database else {
        bail!("{POSTGRES_HINT}");
    };
    let bytes = tokio::fs::read(from_path)
        .await
        .with_context(|| format!("read {}", from_path.display()))?;
    let mut archive =
        ZipArchive::new(std::io::Cursor::new(bytes)).context("not a backup archive")?;
    let mut db_bytes = Vec::new();
    {
        let mut entry = archive
            .by_name("collection.db")
            .map_err(|_| anyhow::anyhow!("archive missing collection.db"))?;
        entry.read_to_end(&mut db_bytes)?;
    }
    if db_bytes.len() < 16 || &db_bytes[..15] != b"SQLite format 3" {
        bail!("collection.db is not a SQLite database");
    }
    // Stage media first so a bad entry aborts before the database is replaced.
    let mut staged: Vec<(String, String, Vec<u8>)> = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        if name.starts_with("media/") {
            let Some((shard, sha)) = valid_media_entry(&name) else {
                bail!("unexpected media entry {name:?} in backup");
            };
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            use sha2::{Digest, Sha256};
            if hex::encode(Sha256::digest(&buf)) != sha {
                bail!("media entry {name:?} does not match its hash");
            }
            staged.push((shard.to_string(), sha.to_string(), buf));
        }
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // Drop stale WAL/SHM files so they are not replayed over the restored file.
    for suffix in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        let _ = tokio::fs::remove_file(PathBuf::from(side)).await;
    }
    tokio::fs::write(path, db_bytes).await?;
    for (shard, sha, bytes) in staged {
        srep_domain::media_fs::write_media(&config.media_dir, &sha, &bytes)
            .await
            .with_context(|| format!("restore media {shard}/{sha}"))?;
    }
    Ok(())
}
