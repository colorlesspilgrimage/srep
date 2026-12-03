# Changelog

## Unreleased

- Redesigned web UI: darker flat theme with a single teal accent, one grey family and one radius scale; light and high-contrast themes follow the same tokens (`scripts/check-theme-contrast.mjs` checks 213 text, accent, border and focus pairs). The primary navigation becomes a bottom tab bar on phones. An empty `#root` no longer pushes the app a viewport down.
- Decks: `GET /api/decks/counts` returns real new, learning and due counts per deck, rolled up over subdecks and honouring the daily limits and day rollover (previously `{"counts": {}}`). The deck list shows them, plus loading, empty, error and overflow states.
- Study, Browse, Stats and Settings: empty, loading, error and overflow states. The answer side no longer shows the question twice when the card back already repeats it.
- Settings → Data: export (srep archive, Anki package, CSV, TSV, plain text) and import with a dry-run preview. Backup and restore stay on the CLI, and the pane shows the commands.
- Settings → Security: add a passkey or security key, and regenerate recovery codes (`POST /api/auth/recovery/regenerate`, which replaces the whole set in one transaction and shows the new codes once).
- Command palette (Ctrl/Cmd+K, or the topbar button): go to a screen, switch theme, study a deck, search cards, log out. On Study, Ctrl+K stays with the study commands. Browse now applies a new `?q=` on the same screen without a page load, and the empty deck list links to Settings → Data.

- Fix passkey setup, login, sessions, API tokens and pairing on Postgres: ids are `text` columns but were bound and decoded as `uuid`, and `app_settings.value` / credential `transports` (`jsonb`) were bound as text, so `srep reset-auth` and the browser setup flow failed. `AuthStore` now has a round-trip test that runs on both SQLite and Postgres, and the `auth-ui` e2e runs on both CI databases.
- Leptos UI: working WebAuthn setup (passkey or security key, one-time recovery codes), passkey login, security-key login and recovery-code login. The signed-in shell now redirects guests to `/setup` or `/login`.
- Import/export is now real (it previously returned canned data): native lossless archives with review history and media, Anki `.apkg` import (legacy and zstd packages) and export, CSV/TSV import with column mapping, and CSV/TSV/plain-text export, with an exact dry-run report. See `docs/import-export.md`.
- `srep backup` / `srep restore` now include media, snapshot SQLite consistently, clear stale WAL files on restore, and fail explicitly on Postgres.

## 2.0.0

- Full stack cutover to Rust (`srep-server`), sqlx migrations, and Leptos WASM UI.
- v1 Node/SvelteKit code archived under `legacy/v1-sveltekit/`.
- Docker default image builds from root `Dockerfile` (Rust). Compose runs a single `srep` service.
- CLI: `srep reset-auth`, `backup`, `restore` (Rust binary).

## 1.0.0 (pre-cutover)

- iOS companion pairing: short-lived pairing codes + QR in Settings → Pair app, Bearer API tokens for native clients, OpenAPI and pairing docs.

## 1.0.0

- Stats screen with review heatmap, retention, forecast, streaks, and FSRS optimizer preview/apply.
- PWA manifest and static-asset service worker.
- Security hardening: API authz sweep, dependency audit in CI.
- Documentation set for install, config, architecture, and threat model.
- Multi-arch Docker release workflow on version tags.

## 0.x (M0–M6)

- WebAuthn auth, decks/notes/cards, FSRS study, browse, settings, import/export/backup.
