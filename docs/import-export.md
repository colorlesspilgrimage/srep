# Import, export and backup

API reference: [openapi.yaml](./openapi.yaml) (`/api/import/dry-run`, `/api/import/apply`, `/api/export`).

## Flow

1. `POST /api/import/dry-run` with the file as the raw body. The import runs in a transaction that is rolled back, so the report is exact (counts, duplicates, merges, warnings) and nothing is written.
2. `POST /api/import/apply` with the returned `importToken` re-runs it for real, atomically. Tokens are single use, expire after 30 minutes and live in server memory (a restart invalidates them).

Imports are idempotent: a note whose GUID already exists is skipped, a deck whose path exists is merged into it, a preset whose id or name exists is reused.

## Formats

| Format | Import | Export | Notes |
|--------|--------|--------|-------|
| `native` | yes | yes | Lossless zip: presets, note types, decks, notes, cards, `review_log`, media. Round-trips into an empty instance identically. |
| Anki `.apkg` | yes | yes | See below. |
| `csv` / `tsv` | yes | yes | One row per note. Export columns: `guid, notetype, deck, tags, <fields…>`. |
| `text` | via `tsv` | yes | Anki-style plain text: fields then tags, tab separated, no header. |

`GET /api/export?deck_id=…` limits any format to a deck subtree.

### Anki `.apkg` import

- Reads legacy `collection.anki2` / `.anki21` and the newer zstd-compressed `collection.anki21b` (schema 18). The newer layout is decoded from its documented structure and covered only by a hand-built test package; it has not been exercised against files exported by a real Anki.
- Decks (with hierarchy), tags, note types, cloze cards (ordinal = cloze index − 1) and deck options (new/review limits, steps, max interval) are imported. Deck options are not read from the newer format.
- Scheduling is converted to FSRS. Cards with review history are replayed through FSRS so `/api/study/verify` stays consistent; other cards get a heuristic state derived from interval and ease. Manual, rescheduled and filtered-deck (cram) review entries are skipped. Pass `history=false` to skip the `review_log` rows.
- Media: referenced images/audio are stored and `src="file.png"` / `[sound:file.mp3]` are rewritten to `{{media:<sha256>}}`. SVG, HTML and other unrecognised types, and files over `SREP_MEDIA_MAX_BYTES`, are skipped with a warning.
- Template changes: `{{FrontSide}}` is inlined, `<script>` is removed. Custom note type CSS, type-in answers, TTS and hint fields are not supported and are reported as warnings.
- A note type named like an existing one is reused only when its fields and front templates match; otherwise it is imported as `<name> (imported)`.

### CSV / TSV import

Query parameters: `deckId` (target deck; optional when a `deck` column exists), `noteTypeId` (default Basic), `header` (default true), `columns` (explicit mapping: field name, `tags`, `guid`, `deck` or `skip`). Without `columns`, header names are matched to field names. Rows whose first field matches an existing note of the same type are skipped.

## Backup and restore (CLI)

`srep backup --out backup.zip` writes a consistent snapshot of the SQLite database (`VACUUM INTO`, safe while the server runs) plus every media file and a manifest. `srep restore --from backup.zip --yes` replaces the database file, removes stale `-wal`/`-shm` files and restores media (each file is checked against its hash). Stop the server before restoring.

Both commands fail with an explicit error on Postgres; use `pg_dump` / `pg_restore` and copy the media directory instead.
