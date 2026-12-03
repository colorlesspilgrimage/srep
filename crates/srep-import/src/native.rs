//! Native lossless archive: a zip of JSON tables plus content-addressed media.
//!
//! ```text
//! manifest.json   {"format":"srep-native","version":1,...}
//! presets.json  note_types.json  decks.json  notes.json  cards.json
//! review_log.json  media.json
//! media/<sha256>
//! ```

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::json;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::collection::{Collection, MediaSource, NoteEntry, ReviewEntry};
use srep_domain::types::MediaRow;

/// An archive read straight from the spooled upload on disk.
pub type Zip = ZipArchive<BufReader<File>>;

pub const FORMAT: &str = "srep-native";
pub const VERSION: u32 = 1;

fn media_path(dir: &Path, sha: &str) -> std::path::PathBuf {
    dir.join(&sha[..2]).join(sha)
}

fn put_json<W: Write + std::io::Seek, T: Serialize>(
    zip: &mut ZipWriter<W>,
    name: &str,
    value: &T,
) -> Result<()> {
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(name, opts)?;
    serde_json::to_writer(&mut *zip, value)?;
    Ok(())
}

/// Write the archive to `out`. Media files missing on disk are listed in the
/// manifest (`missingMedia`) rather than silently dropped.
pub fn write_archive<W: Write + std::io::Seek>(
    out: W,
    col: &Collection,
    media_dir: &Path,
    now_ms: i64,
    dialect: &str,
) -> Result<Vec<String>> {
    let mut zip = ZipWriter::new(out);
    let mut included: Vec<&MediaRow> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for m in &col.media {
        let path = media_path(media_dir, &m.sha256);
        match std::fs::File::open(&path) {
            Ok(mut f) => {
                zip.start_file(format!("media/{}", m.sha256), stored)?;
                std::io::copy(&mut f, &mut zip)?;
                included.push(m);
            }
            Err(_) => missing.push(m.sha256.clone()),
        }
    }
    let media_meta: Vec<&MediaRow> = included;
    put_json(&mut zip, "presets.json", &col.presets)?;
    put_json(&mut zip, "note_types.json", &col.note_types)?;
    put_json(&mut zip, "decks.json", &col.decks)?;
    put_json(&mut zip, "notes.json", &col.notes)?;
    put_json(&mut zip, "cards.json", &col.cards)?;
    put_json(&mut zip, "review_log.json", &col.reviews)?;
    put_json(&mut zip, "media.json", &media_meta)?;
    put_json(
        &mut zip,
        "manifest.json",
        &json!({
            "format": FORMAT,
            "version": VERSION,
            "exportedAt": now_ms,
            "sourceDialect": dialect,
            "counts": {
                "presets": col.presets.len(),
                "noteTypes": col.note_types.len(),
                "decks": col.decks.len(),
                "notes": col.notes.len(),
                "cards": col.cards.len(),
                "reviews": col.reviews.len(),
                "media": media_meta.len(),
            },
            "missingMedia": missing,
        }),
    )?;
    zip.finish()?;
    Ok(missing)
}

/// True when the zip looks like a native archive.
pub fn is_native(archive: &mut Zip) -> bool {
    archive.by_name("manifest.json").is_ok()
}

pub fn read_limited<R: Read>(mut r: R, limit: u64) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    r.by_ref().take(limit + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        bail!("archive_entry_too_large");
    }
    Ok(buf)
}

pub struct ZipMedia {
    pub archive: Zip,
    pub limit: u64,
}

impl MediaSource for ZipMedia {
    fn load(&mut self, row: &MediaRow) -> Result<Vec<u8>> {
        let entry = self
            .archive
            .by_name(&format!("media/{}", row.sha256))
            .with_context(|| format!("media {} missing from archive", row.sha256))?;
        read_limited(entry, self.limit)
    }
}

pub struct Parsed {
    pub collection: Collection,
    pub media: ZipMedia,
    pub missing_media: Vec<String>,
}

/// `entry_limit` caps each JSON table; `media_limit` caps each media file.
pub fn parse(file: File, entry_limit: u64, media_limit: u64) -> Result<Parsed> {
    let mut archive = ZipArchive::new(BufReader::new(file)).context("not a zip archive")?;
    let manifest: serde_json::Value = {
        let entry = archive
            .by_name("manifest.json")
            .map_err(|_| anyhow!("missing manifest.json"))?;
        serde_json::from_slice(&read_limited(entry, 1 << 20)?)?
    };
    if manifest["format"] != FORMAT {
        bail!("unknown_format");
    }
    let version = manifest["version"].as_u64().unwrap_or(0);
    if version == 0 || version > u64::from(VERSION) {
        bail!("unsupported_version");
    }
    let missing_media: Vec<String> = manifest["missingMedia"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    fn table<T: serde::de::DeserializeOwned>(
        archive: &mut Zip,
        name: &str,
        limit: u64,
    ) -> Result<Vec<T>> {
        let entry = archive
            .by_name(name)
            .map_err(|_| anyhow!("missing {name}"))?;
        serde_json::from_slice(&read_limited(entry, limit)?)
            .with_context(|| format!("invalid {name}"))
    }

    let notes: Vec<NoteEntry> = table(&mut archive, "notes.json", entry_limit)?;
    let reviews: Vec<ReviewEntry> = table(&mut archive, "review_log.json", entry_limit)?;
    let collection = Collection {
        presets: table(&mut archive, "presets.json", entry_limit)?,
        note_types: table(&mut archive, "note_types.json", entry_limit)?,
        decks: table(&mut archive, "decks.json", entry_limit)?,
        notes,
        cards: table(&mut archive, "cards.json", entry_limit)?,
        reviews,
        media: table(&mut archive, "media.json", entry_limit)?,
    };
    validate(&collection)?;
    Ok(Parsed {
        collection,
        media: ZipMedia {
            archive,
            limit: media_limit,
        },
        missing_media,
    })
}

/// Referential-integrity and shape checks so a hostile or corrupt archive
/// fails with a clear error instead of tripping a database constraint.
fn validate(col: &Collection) -> Result<()> {
    let nt: std::collections::HashMap<&str, &srep_domain::types::NoteTypeWithTemplates> =
        col.note_types.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut note_ids = HashSet::new();
    for n in &col.notes {
        let t = nt
            .get(n.note.note_type_id.as_str())
            .ok_or_else(|| anyhow!("invalid_archive: note {} has unknown note type", n.note.id))?;
        if n.note.fields.len() != t.fields.len() {
            bail!("invalid_archive: note {} has wrong field count", n.note.id);
        }
        if !note_ids.insert(n.note.id.as_str()) {
            bail!("invalid_archive: duplicate note id {}", n.note.id);
        }
    }
    let tpl_ids: HashSet<&str> = col
        .note_types
        .iter()
        .flat_map(|t| t.templates.iter().map(|x| x.id.as_str()))
        .collect();
    let deck_ids: HashSet<&str> = col.decks.iter().map(|d| d.id.as_str()).collect();
    let mut card_ids = HashSet::new();
    for c in &col.cards {
        if !note_ids.contains(c.note_id.as_str()) {
            bail!("invalid_archive: card {} has unknown note", c.id);
        }
        if !tpl_ids.contains(c.template_id.as_str()) {
            bail!("invalid_archive: card {} has unknown template", c.id);
        }
        if let Some(d) = &c.deck_id {
            if !deck_ids.contains(d.as_str()) {
                bail!("invalid_archive: card {} has unknown deck", c.id);
            }
        }
        if !card_ids.insert(c.id.as_str()) {
            bail!("invalid_archive: duplicate card id {}", c.id);
        }
    }
    for r in &col.reviews {
        if !card_ids.contains(r.card_id.as_str()) {
            bail!("invalid_archive: review {} has unknown card", r.id);
        }
    }
    for m in &col.media {
        if !srep_domain::core::media_rules::is_sha256_hex(&m.sha256) {
            bail!("invalid_archive: bad media hash");
        }
    }
    Ok(())
}
