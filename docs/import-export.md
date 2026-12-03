# Import, export and backup

API reference: [openapi.yaml](./openapi.yaml) (`/api/import/dry-run`, `/api/import/apply`, `/api/export`).

## Flow

1. `POST /api/import/dry-run` with the file as the raw body. The server streams the upload to a temporary file (never into memory), reads it, runs the import in a transaction that is rolled back, and returns an exact report (counts, duplicates, merges, warnings) and an `importToken`. Nothing is written to the library.
2. `POST /api/import/apply` with the token re-runs the import for real from the temporary file, so the upload is not sent twice. Media is verified and written first, then the database rows go in as one transaction; if that fails the media written by the run is removed. Tokens are single use, expire after 30 minutes and live in server memory (a restart invalidates them).
3. `POST /api/import/discard` with the token deletes the temporary file at once. Settings -> Data calls it when you cancel a preview or choose another file. A background janitor also removes files whose token expired, and the server removes leftover files from a previous run at start-up.

At most two previews are held at a time (the oldest is dropped, with its file, when a third arrives).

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

## Large imports

The supported maximum is **200 MiB per file** (`SREP_IMPORT_MAX_BYTES`, the size of the `.apkg` or `.zip` as uploaded). This is a limit on the upload; a package may hold more once unpacked, and each entry inside it is capped at four times the limit. Media files are capped separately at `SREP_MEDIA_MAX_BYTES` (10 MiB) and skipped with a warning above that. Raise `SREP_IMPORT_MAX_BYTES` only together with the disk and proxy settings below.

What the server needs:

- **Disk**: `SREP_IMPORT_TMP_DIR` (default `<temp dir>/srep-import`) holds the upload, and for Anki packages the unpacked collection database, while a preview is pending. Budget two files of the maximum size plus the unpacked collection (a few times the compressed size for a text-heavy collection). In a container, point it at a volume with that room, not at a small `tmpfs`. Media is then stored under `SREP_MEDIA_DIR`.
- **Memory**: bounded by what is parsed, not by the file size. Uploads, zip entries and media are streamed through fixed buffers; the Anki collection and the srep archive tables are read in one pass. Measured with 20,000 notes, 22,000 cards, 18,000 review entries and 5,000 media files in a ~190 MB file (release build, SQLite): the server grew by 30 to 110 MB during the preview and 4 to 62 MB during the apply, peaking at 260 MB for a fresh process. After several such imports in one process the resident size plateaus around 350 to 600 MB because the allocator keeps freed pages; it does not grow without bound. Before uploads were streamed to disk the same kind of import (whole file in memory, parsed twice) peaked at about 575 MB during the preview and about 990 MB during the apply.
- **Time**: about 12 to 15 s for upload plus preview (the upload itself was capped at 40 MB/s in the test) and 9 to 12 s for apply on a development machine, with an apply that reads the file a second time. Slower disks and a remote client scale this; the upload is bounded by the client's bandwidth.
- **Reverse proxy**: the upload is one request and the apply is one long request with no progress until it returns. Raise the body limit, and the read and send timeouts, as shown in [install.md](install.md#large-imports-behind-a-proxy). A proxy that buffers the whole request (nginx default) needs the same disk again.
- **Both databases** are supported and exercised at this size (SQLite and Postgres 16). The apply uses one transaction, so on SQLite the write lock is held for the database phase only (media is written before it opens); on Postgres the rows are inserted one statement at a time, which is correct but not tuned: it adds a few seconds at this size.

What the browser shows: a progress bar during upload (cancellable, nothing is kept), a "this is a large file" notice above 50 MiB, then the exact preview, then the apply. An upload over the limit is refused from its `Content-Length` before any of it is read.

Limits that remain:

- The apply request does not report progress while it runs, and it fails if a proxy in front cuts it off. The database part is a transaction, so a cut-off apply adds nothing, but media written before it may need a retry (re-running is safe: imports are idempotent and files are content-addressed).
- CSV, TSV and text imports are still read into memory whole, so they are bounded by memory rather than by the 200 MiB figure in practice; real card files are far smaller.
- Packages from real Anki in the newer layout (`collection.anki21b`) were checked at this size with a self-generated file in the same structure, not a 200 MB export from Anki itself.
- Memory is not returned to the operating system after an import, only reused.
- Only one large import at a time is sensible: two concurrent previews are allowed, a third evicts the oldest.

To reproduce the measurements, run `SREP_E2E_LARGE=1 SREP_E2E_RUST=1 npx playwright test e2e/large-import.test.ts` (needs about 1.5 GB of free disk and several minutes; the fixtures are generated into a temporary directory and deleted afterwards). It is skipped otherwise and is not part of CI.

## Backup and restore (CLI)

`srep backup --out backup.zip` writes a consistent snapshot of the SQLite database (`VACUUM INTO`, safe while the server runs) plus every media file and a manifest. `srep restore --from backup.zip --yes` replaces the database file, removes stale `-wal`/`-shm` files and restores media (each file is checked against its hash). Stop the server before restoring.

Both commands fail with an explicit error on Postgres; use `pg_dump` / `pg_restore` and copy the media directory instead.
