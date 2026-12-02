# Changelog

## Unreleased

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
