# DbGate.rs Pre-GPUI Functional Verification & Regression Matrix

This document defines the reproducible functional baseline for **DbGate.rs** (Tauri 2 + Svelte 4 + Rust) prior to the GPUI migration, and serves as the **functional parity gate** during and after migrating to `crates/dbgate-core` + `crates/dbgate-gpui`.

---

## 1. Quick Start & Reproducible Commands

All test scripts require **Node >= 24** (uses built-in `node:test` and `node:assert/strict` with zero extra npm dependencies), **Rust**, and **Docker Desktop / Docker Engine** (for `--live` and `--keep`).

| Command | What It Runs | Docker Required? |
| --- | --- | --- |
| `npm run test:web` | 65 pure-logic frontend unit tests across all 7 modules in `src/*.js` (`tests/web/*.test.mjs`) | No |
| `npm run test:functional` | `test:web` → `build:web` → Rust unit tests (auto-detects pre-GPUI `src-tauri` or post-Phase-1 Cargo workspace) | No |
| `npm run test:live` | Full `test:functional` + ephemeral TLS/mTLS certs + disposable Docker PG 16 & Redis 7 + fixture seeding + all `#[ignore]` Rust live integration tests (`--test-threads=1`) + clean teardown | Yes |
| `node tests/run-functional-tests.mjs --keep` | Spins up & seeds disposable Docker PG 16 + Redis 7 (with TLS/mTLS certs in OS temp dir), leaves containers running, and prints connection details for manual Tauri / GPUI UI testing | Yes |
| `node tests/run-functional-tests.mjs --live --keep` | Runs the full `--live` suite and leaves the seeded Docker DBs running afterward | Yes |
| `node tests/run-functional-tests.mjs --down` | Tears down disposable Docker containers/volumes and deletes ephemeral temp certs | Yes |

### Workspace Auto-Detection (Pre-GPUI & Post-Phase-1 Compatibility)

`tests/run-functional-tests.mjs` automatically detects whether `crates/dbgate-core/Cargo.toml` exists:
- **Pre-GPUI layout** (`src-tauri/Cargo.toml` only): runs `cargo test --manifest-path src-tauri/Cargo.toml` for unit tests and `--ignored --test-threads=1` for live tests.
- **Post-Phase-1 Cargo workspace layout** (`Cargo.toml` + `crates/dbgate-core/Cargo.toml`): runs `cargo test --workspace` for unit tests, discovers `#[ignore]` tests in both `dbgate-core` and `dbgate-tauri`, and executes them with `--test-threads=1`.

### Disposable Docker Environment (`tests/docker/`)

- **Non-conflicting localhost ports**: PostgreSQL 16 on `127.0.0.1:55432` (plain + TLS + strict `dbgate_mtls`), Redis 7 on `127.0.0.1:56379` (plain) and `127.0.0.1:56380` (TLS + optional mTLS).
- **Zero committed secrets**: Ephemeral CA, server SAN (`localhost`, `pg-internal.mvp.test`, `127.0.0.1`), and encrypted mTLS client key (`CN=dbgate_mtls`) are generated at runtime under `os.tmpdir()` by `tests/docker/generate-certs.mjs`, and ephemeral test passwords are generated per run by `tests/run-functional-tests.mjs`.
- **Safe coexistence with Rust live tests**: All Rust `#[ignore]` tests isolate mutations into dedicated schemas (`dbgate_preview_test`, `dbgate_tauri_test`, `dbgate_ddl_edit_test`), prefixed Redis keys (`__dbgate_mut_<pid>:*`), or isolated macOS Keychain services (`org.dbgate.tauri.live-test.<pid>`) and clean up on completion, leaving seeded fixtures intact for `--keep` manual inspection.

---

## 2. Baseline Verification Snapshot

Executed against pre-GPUI baseline (macOS Apple Silicon, Node `v24.24.0`, `rustc 1.93.0`, Docker `postgres:16-alpine` + `redis:7-alpine`):

| Suite | Command | Result |
| --- | --- | --- |
| Frontend pure-logic unit tests | `npm run test:web` | **65 passed, 0 failed** (7 test files, 22 suites, <100 ms) |
| Frontend production bundle | `npm run build:web` | **PASS** (`dist/main.js`, `dist/main.css`, assets) |
| Rust unit tests (pre-GPUI) | `cargo test --manifest-path src-tauri/Cargo.toml` | **64 passed, 0 failed, 7 ignored** |
| Docker live integration tests | `npm run test:live` (`--ignored --test-threads=1`) | **7 passed, 0 failed** (PG plain/TLS/mTLS/DDL/edit/preview, macOS Keychain, Redis plain/TLS/mTLS/mutations/SSH) |

---

## 3. Feature-by-Feature Functional Verification & GPUI Parity Matrix

Legend: **Auto (Web)** = `tests/web/*.test.mjs`, **Auto (Rust)** = `cargo test` unit tests, **Auto (Live)** = Docker-backed `#[ignore]` tests via `npm run test:live`, **Manual (`--keep`)** = UI check against `node tests/run-functional-tests.mjs --keep`.

### 3.1 Connections, Profiles, Folders & Workspace Persistence

| ID | Feature | Automated Coverage | Manual UI / GPUI Parity Step (`--keep`) | GPUI Parity Target |
| --- | --- | --- | --- | --- |
| CON-01 | Connect PG via Params & URI (including omitted `/dbname`) | Auto (Rust): `postgres::tests::params_builds_localhost_and_remote_specs`, `uri_supports_standard_postgres_*`, `optional_database_resolution_*`; Auto (Live): `live_postgres` | Connect to `localhost:55432` with Params (DB empty) and with URI; verify default DB connects and `mvp_primary`/`mvp_secondary` appear in switcher | Exact parity |
| CON-02 | Connect Redis via Params & URI (plain & `rediss://`, omitted `/db`) | Auto (Rust): `redis_db::tests::redis_uri_and_params_parsing_hide_secrets`; Auto (Live): `live_redis` | Connect to `127.0.0.1:56379` (plain) and `127.0.0.1:56380` (TLS); verify DB 0..15 switcher and initial SCAN | Exact parity |
| CON-03 | Test Connection (`test_connection`) without opening persistent session or mutating saved secrets | Auto (Rust): `profiles::tests::merge_test_secrets_*`, `redis_ssh_key_passphrase_*`; Auto (Live): `live_saved_connections_keychain_persistence`, `live_redis`, `live_redis_ssh` | Click **Test connection** with valid and wrong passwords; verify latency/version/TLS/SSH badges and zero leaked passwords | Exact parity |
| CON-04 | Saved connection profiles (`connections.json`, `0600` perms, zero secrets on disk) | Auto (Rust): `profiles::tests::profile_roundtrip_strips_uri_secrets_*`, `keep_existing_secrets_*`; Auto (Live): `live_saved_connections_keychain_persistence` | Save PG & Redis profiles, restart app, verify profiles reload and `connections.json` contains no passwords/URIs | Shared `connections.json` format |
| CON-05 | macOS Keychain secret storage, keep-existing-secrets, and safe delete | Auto (Live): `profiles::tests::live_saved_connections_keychain_persistence` (real macOS Keychain isolated service) | Save with Keychain checked, reconnect after restart without retyping password, delete profile and verify Keychain entry removed | Must keep `DEFAULT_KEYCHAIN_SERVICE = "org.dbgate.tauri"` |
| CON-06 | Connection folders (create, rename, collapse, safe delete to root) & custom reordering | Auto (Rust): `profiles::tests::folders_custom_ordering_safe_delete_and_legacy_json_compat`; Auto (Web): `ipc.test.mjs` (`sortFolders`, `sortProfiles`, `buildTreeGroups`, `computeContainerOrders`) | Create folder, drag/reorder saved + unsaved sessions across folders & root, delete folder, verify connections move to root with secrets intact | Exact parity |
| CON-07 | Connection appearance (color palette, production warning badge) | Auto (Web): `connectionAppearance.test.mjs` | Set custom color and **Mark as production** on a connection; verify sidebar accent, tab tint, and Object Finder `⚠ Production` badge | Exact parity |
| CON-08 | Workspace auto-restore & recent connections (max 5, never stores ad-hoc sessions or secrets) | Auto (Web): `workspaceRestore.test.mjs`; Auto (Rust): `profiles::tests::prepare_connect_with_database_overrides_target_db_for_pg_and_redis` | Connect saved Keychain profile, switch to `mvp_secondary`, restart app; verify profile auto-reconnects to `mvp_secondary` while non-secret ad-hoc connections do not | Exact parity |

### 3.2 Transport Security: TLS / mTLS & SSH Tunneling

| ID | Feature | Automated Coverage | Manual UI / GPUI Parity Step (`--keep`) | GPUI Parity Target |
| --- | --- | --- | --- | --- |
| SEC-01 | PostgreSQL SSL modes (`disable`, `prefer`, `require`, `verify-ca`, `verify-full`) | Auto (Rust): `postgres::tests::real_openssl_untrusted_cert_*`, `server_without_tls_*`, `tls_error_chain_*`; Auto (Live): `live_postgres`; Auto (Web): `ipc.test.mjs` (SSL badges & tooltips) | Connect with `verify-full` without CA (expect `tls_certificate`), then provide printed `ca.crt` path (expect `TLS` + `CA` badge) | Exact parity |
| SEC-02 | PostgreSQL & Redis custom CA + mTLS with encrypted client key & passphrase | Auto (Rust): `ssl::tests::*`, `postgres::tests::custom_ca_and_mtls_encrypted_key_handshake_in_process`, `redis_db::tests::real_redis_custom_ca_and_mtls_encrypted_key_handshake`; Auto (Live): `live_postgres` (`dbgate_mtls`), `live_redis` (`rediss://`), `live_saved_connections_keychain_persistence` | Connect as `dbgate_mtls` with `ca.crt`, `client.crt`, `client.key`, wrong passphrase (expect `tls_certificate` without leaking passphrase), then valid passphrase (expect `CA · mTLS` badge) | Exact parity |
| SEC-03 | SSH tunnel (password auth, private key + passphrase, `known_hosts` TOFU/strict, tunnel reuse on `switch_database`) | Auto (Rust): `ssh::tests::*`, `postgres::tests::ssh_tunnel_verify_full_*`, `tunneled_spec_preserves_target_hostname_*`, `redis_db::tests::redis_reports_denied_ssh_forward_*`; Auto (Live): `live_redis_ssh` | Configure SSH tunnel with password and encrypted key; switch database and verify SSH badge persists without re-authenticating | Exact parity |
| SEC-04 | Error redaction (no passwords, URIs, or PEM private keys in UI errors/logs) | Auto (Rust): `postgres::tests::uri_validation_hides_credentials_*`, `ssh::tests::validation_hides_ssh_secrets_*`, `ssl::tests::normalize_*`; Auto (Web): `ipc.test.mjs` (`sanitizeErrorMessage`, `normalizeError`) | Trigger auth error via URI with password and bad PEM key; confirm `[connection string redacted]` / no secret echo | Exact parity |

### 3.3 PostgreSQL Workbench

| ID | Feature | Automated Coverage | Manual UI / GPUI Parity Step (`--keep`) | GPUI Parity Target |
| --- | --- | --- | --- | --- |
| PG-01 | Unified explorer tree (schemas, tables, views, materialized views, search, kind filter, refresh, DB switch) | Auto (Live): `live_postgres` (`mvp_primary` ↔ `mvp_secondary`, `public."order items"`, views, non-fatal `3D000` switch error) | Browse `public` & `analytics` schemas, filter by `order`, toggle Tables/Views, switch to `mvp_secondary` and back | Exact parity |
| PG-02 | SQL Editor (`⌘/Ctrl+Enter`, selection vs full script, multi-statement, SQL error recovery) | Auto (Rust): `postgres::preview::tests::*` (8 tests); Auto (Live): `live_query_preview_stops_at_row_limit`, `live_postgres` (`1/0` → SQLSTATE `22012` → `SELECT 42` recovers) | Run `SELECT 1/0`, verify SQLSTATE `22012` banner without losing session, highlight `SELECT 42` and press `⌘Enter` | Exact parity (plus SQL syntax highlighting) |
| PG-03 | Preview row/byte caps (500 rows or ~4 MiB) & non-truncation of `VOLATILE`/DML/multi-statement SQL | Auto (Rust): `postgres::tests::truncation_metadata_*`, `postgres::preview::tests::*`; Auto (Live): `live_query_preview_stops_at_row_limit`, `live_postgres` | Run `SELECT * FROM public.large_records` (3,000 rows); verify 500-row cap notice without total count, and run `SELECT repeat('x', 1000000) FROM generate_series(1, 10)` for byte limit | Exact parity |
| PG-04 | Query timeout cancellation & server disconnect handling (`pg_terminate_backend`) | Auto (Rust): `postgres::tests::stalled_tcp_server_*`, `tests::session_drops_immediately_*`; Auto (Live): `live_postgres` (`CancelToken` + `pg_stat_activity` check) | Run `SELECT pg_sleep(60)` or terminate backend; verify spinner ends, editor SQL stays intact and is not auto-re-executed, and Reconnect works | Exact parity |
| PG-05 | Table & View DDL viewer (tables with spaces, generated cols, indexes, comments, views, MVs, Copy & Open in SQL tab) | Auto (Live): `live_pg_ddl_and_data_editing` (`pg_get_ddl` for `"order items"`, view, materialized view, missing relation error) | Open `public."order items"` and `public.order_items_mv` → switch to **DDL** tab → verify full DDL, Copy, and Open in SQL tab | Exact parity |
| PG-06 | Data Viewer querying: limit (1..5000), quickFilter, structured column filters (11 operators), multi-column sort | Auto (Rust): `pg_table::tests::table_data_limit_filters_and_sort_builders_*`, `multi_column_sort_*`; Auto (Live): `live_pg_ddl_and_data_editing` | Open `public.large_records`, set limit `2000`, filter `category = '전자제품'` + `score IS NOT NULL`, Shift+Click multi-sort `region ASC, score DESC`, test quickFilter `특수` | Exact parity (virtualized scrolling) |
| PG-07 | Inline table editing: single PK, composite PK, PK-less `ctid` + `expectedCells`, read-only views/generated cols | Auto (Rust): `pg_table::tests::sql_builders_*`, `ctid_builder_*`; Auto (Live): `live_pg_ddl_and_data_editing` (SQLi literal, DEFAULT, `""` vs `NULL`, atomic rollback `23505`, `ctid` stale conflict); Auto (Web): `workspaceChanges.test.mjs`, `ipc.test.mjs` | Edit `public."order items"` (PK), `public.composite_allocations` (composite PK), `public.event_logs_no_pk` (ctid notice), and verify `public.order_items_summary_view` & `upper_sku` are read-only | Exact parity |
| PG-08 | Type-aware cell editors (Boolean `t/f/Space`, Date/Time/Timestamptz picker preserving frac/TZ, JSON pretty/minify modal, Long/Multiline text modal) | Auto (Web): `pgTypeEditor.test.mjs` (all types, arrays fallback, UTF-8 byte counter, JSON lazy cache, temporal TZ preservation) | Edit `active`, `order_date`, `updated_at`, `payload` (JSONB), and `label` (row 4 long multiline Korean) on `public."order items"` | Parity (fix F-01 & F-02) |
| PG-09 | Foreign Key navigation (`⌘↓` outgoing FK→PK, incoming PK←FK, composite FK, self-ref FK, NULL guard, chooser filter) | Auto (Live): `live_pg_ddl_and_data_editing` (outgoing/incoming/composite/self-ref + seeded `order_notes` & `analytics.order_audit`); Auto (Web): `ipc.test.mjs` (`resolveFkNavigationTargets`) | Select `id=1` on `public."order items"` and press `⌘↓` → chooser lists `public.order_notes` & `analytics.order_audit`; press `⌘↓` on `item_id=NULL` in `order_notes` → NULL hint; test `composite_allocation_tasks` composite & self-ref FK | Parity (fix F-02 in chooser) |
| PG-10 | Column resize, drag-to-reorder, reset columns, keyboard grid navigation (`Arrows`, `Enter`/`F2`, `⌘⌫`, `⌘↵`) | Manual UI (grid DOM/pointer handlers) | Resize & drag columns on `public.large_records`, click **Reset columns**, navigate cells with arrows, stage delete with `⌘⌫`, save with `⌘↵` | Exact parity |
| PG-11 | Copy & Export (CSV, TSV, JSON, SQL INSERT, Markdown; cell/row copy; native UTF-8 file save dialog) | Auto (Web): `exportFormat.test.mjs`; Auto (Rust): `tests::save_text_file_helpers_*` | Copy & export `public."order items"` and `public.large_records` in all 5 formats; inspect Korean UTF-8, `NULL`, bigint `9007199254740993`, quotes, and newlines | Parity (fix F-06 duplicate cols in SQL) |

### 3.4 Redis Workbench

| ID | Feature | Automated Coverage | Manual UI / GPUI Parity Step (`--keep`) | GPUI Parity Target |
| --- | --- | --- | --- | --- |
| RD-01 | Key browser: SCAN pagination (`Load more`), glob pattern (`user:*`), type filter, client filter, DB switch (0..15) | Auto (Live): `live_redis` (DB 0 ↔ DB 1, invalid/out-of-range DB error recovery) | Scan `user:*`, filter by type (`hash`/`zset`), switch to DB 1 (`db1:only_key`), switch back to DB 0 | Exact parity |
| RD-02 | Key value preview across String, Hash, List, Set, ZSet + truncation (>256 KiB string, >500 items) & binary read-only guard | Auto (Rust): `redis_db::tests::decode_redis_bytes_*`, `redis_utf8_truncation_*`, `redis_array_formatting_*`; Auto (Live): `live_redis` (`app:greeting`, `app:large_string`, `user:1001`, `queue:big_list`, `leaderboard:2026`) | Open `app:greeting`, `app:large_string` (256 KiB read-only banner), `binary:sample` (binary read-only banner), `queue:big_list` (500-item banner), `user:1001`, `tags:featured`, `leaderboard:2026` | Exact parity |
| RD-03 | Key mutations & TTL management (String EX/KEEPTTL/PERSIST, Hash add/edit/rename/delete, List head/tail push/edit, Set add/remove, ZSet add/score/remove) | Auto (Live): `live_redis_key_mutations` (all 10 ops, WRONGTYPE guard, duplicate rename guard, negative list index, NaN score); Auto (Web): `workspaceChanges.test.mjs` (`redisChanges`, `remainingRedisDraft`, `redisSaveInput`) | Edit `session:ephemeral` TTL & Persist, rename a field in `hash:config`, LPUSH/RPUSH `list:recent_events`, update score in `zset:expiring_scores`, test dirty-tab close guard | Exact parity |
| RD-04 | Redis Console CLI (quotes, escapes, Korean UTF-8, multiline, selection run, WRONGTYPE recovery, timeout) | Auto (Rust): `redis_db::tests::redis_command_tokenizer_*`, `redis_error_classification_*`; Auto (Live): `live_redis` (`HGETALL app:greeting` → `WRONGTYPE` → `PING`, `BLPOP` timeout) | Run `SET test:kr "한글 값"\nGET test:kr` and `HGETALL app:greeting`; verify WRONGTYPE does not drop connection | Exact parity |

### 3.5 Shell UX, Shortcuts, Korean IME, i18n & OTA Updater

| ID | Feature | Automated Coverage | Manual UI / GPUI Parity Step (`--keep`) | GPUI Parity Target |
| --- | --- | --- | --- | --- |
| UX-01 | Multi-connection workspace tabs, grouped by DB, dirty close guard (`Save` / `Discard` / `Review`), MRU switcher (`Ctrl+Tab`) | Auto (Web): `workspaceChanges.test.mjs` | Open PG + Redis tabs across 2 connections, stage edits, press `⌘W` to trigger guard, cycle tabs with `Ctrl+Tab` / `Ctrl+Shift+Tab` | Exact parity |
| UX-02 | Quick Object Finder (`⌘P` / `Ctrl+P`) across active PG tables/views & Redis keys | Manual UI (verified IME guard in `ObjectFinder.svelte:76`) | Press `⌘P`, type `order` and Korean `한글` or `user:1001`, navigate with arrows, press `Enter` to open tab | Exact parity |
| UX-03 | Font size controls (`⌘+`, `⌘-`, `⌘0`, reset button) | Manual UI (`WorkbenchShell.svelte`) | Press `⌘+`/`⌘-`/`⌘0`; verify both data grid and SQL/Redis editor fonts scale and reset | Exact parity |
| UX-04 | macOS native shortcuts (`⌘W` close tab without closing window, `⌘R` refresh, `⌘Q` double-press/1s hold quit confirmation, `Esc` overlay dismiss in fullscreen) | Auto (Rust): `mac_shortcuts::tests::*` (3 tests for Quit double-press, 1s hold, blur reset) | Press `⌘Q` once (hint banner), press twice or hold 1s (quit confirm); enter macOS fullscreen, open `⌘P`, press `Esc` (closes overlay without exiting fullscreen) | Exact parity in native macOS GPUI app |
| UX-05 | Korean IME composition across SQL editor, Redis console, Object Finder, PG inline cell editor, FK chooser, connection form | Manual UI (audit uncovered real baseline defects F-02 & F-03 below!) | Type `한글 테스트` with macOS 2-Set Korean IME in every input and press `Enter`/`Esc` during active composition; confirm no premature commit/jump/close | **Must fix F-02 & F-03 in GPUI** |
| UX-06 | Bilingual localization (`ko` / `en`, 582 keys, interpolation, `<html lang>` sync) | Auto (Web): `i18n.test.mjs` (100% key parity, placeholder parity, non-empty check, static scan of all `src/` `t()` calls) | Click language toggle (`KO`/`EN`); verify immediate translation across tree, modals, workbenches, and error labels | Exact parity |
| UX-07 | OTA software updater (`get_app_version`, `check_for_update`, `install_update`, `restart_app`, signature verification & progress bar) | Auto (Rust): `updater::tests::*` (date formatting, camelCase IPC contract, non-disconnecting error mapping) | Open **Check for Updates…** from app menu or version pill; verify checking/up-to-date/error states without affecting open DB sessions | Evaluate native updater strategy post-GPUI |

---

## 4. Pre-GPUI Functional Issues & Edge-Case Bugs Discovered

All findings below were verified directly against the read-only pre-GPUI baseline (`src/` and `src-tauri/` untouched) and should be tracked for fixing either on the baseline or during GPUI parity implementation.

| ID | Severity | Location | Issue & Reproduction | GPUI Parity Action |
| --- | --- | --- | --- | --- |
| **F-01** | Medium | `src/pgTypeEditor.js:253` (`formatCellDisplay`) | Truncated cell size badge computes `formatByteSize(len)` using UTF-16 code-unit length (`str.length`) instead of `getUtf8ByteLength(str)` (defined right above on line 212 and used properly in `src/PostgresWorkbench.svelte:4184`). For a 500-character Korean string (1,500 UTF-8 bytes), the cell badge inaccurately displays `500 B` instead of `1.5 KB`. | Always compute display byte sizes from Rust `str::len()` (UTF-8 bytes). |
| **F-02** | High | `src/PostgresWorkbench.svelte:2562-2573` (`handleCellKeydown`), `2433-2447` (`handleTemporalInputKeydown`), `1396-1416` (FK chooser `handleWindowKeydown`) | Missing `event.isComposing \|\| event.keyCode === 229` IME composition guards on `Enter` and `Escape`. On macOS Korean IME, pressing `Enter` to confirm the final syllable immediately commits/closes the inline cell editor or triggers `executeFkJump()` in the FK chooser; pressing `Escape` discards the cell edit instead of canceling composition. (Compare with `src/ObjectFinder.svelte:76`, which correctly checks both.) | Ensure GPUI inline cell editor and popovers honor macOS `NSTextInputClient` marked-text state before handling `Enter`/`Escape`. |
| **F-03** | Low-Med | `src/WorkbenchShell.svelte:601,611,617,653` | Global shortcut handler checks `!event.isComposing` but omits `event.keyCode !== 229`, which WebKit/WKWebView can emit on composition-ending `keydown` events. | Handled natively by GPUI `InputHandler` marked-text lifecycle; verify explicitly on macOS Korean IME. |
| **F-04** | Medium | `src/workspaceChanges.js:6` (`hasChanges`) | `hasChanges(tab)` returns `Boolean(... \|\| Object.keys(tab.stagedUpdates).length)` without checking whether nested row maps are non-empty or reference editable columns/existing rows, diverging from `countPgDirtyChanges` (`src/ipc.js:384-416`) and `buildPgTableChangesInput` (`src/ipc.js:322-370`). If an empty `{ [rowId]: {} }` remains in `stagedUpdates`, the close guard prompts for unsaved changes even though `dirtyCount === 0` and `pgChanges()` emits zero updates. | Derive dirty boolean directly from the same canonical change counter / non-empty diff model. |
| **F-05** | Low | `src/connectionAppearance.js:37-52` (`saveAppearance`) | When `profileId` is falsy (`null`/`""`), `saveAppearance` skips updating `appearanceCache` but still writes `localStorage.setItem('dbgate.appearance.' + profileId, ...)` (creating `'dbgate.appearance.null'` or `'dbgate.appearance.'`). It also writes the raw unsanitized object to `localStorage` instead of the sanitized `{ color, production }` cached in memory. | Guard non-empty `profileId` and persist sanitized appearance DTOs only. |
| **F-06** | Low | `src/exportFormat.js:170-191` (`formatSqlInsert`) | Unlike `formatJson` and `formatRowJson`, `formatSqlInsert` does not disambiguate duplicate column names returned by ad-hoc JOIN queries (e.g., `SELECT a.id, b.id FROM ...`), emitting invalid SQL `INSERT INTO "query_result" ("id", "id") VALUES (...);`. | Either disambiguate duplicate column names when targeting fallback `"query_result"` or warn clearly. |
| **F-07** | Low | `src/workspaceRestore.js:3,47-51` | Module-level `lastPersistedValue` cache is not invalidated if `localStorage` is cleared externally between calls (unlike `connectionAppearance.js`'s `storage` listener); a subsequent `rememberWorkspace` with an unchanged payload skips `localStorage.setItem`. | N/A in native Rust state file persistence (atomic write on explicit state change). |

---

## 5. Known Test Coverage Gaps (Track During GPUI Migration)

1. **Live PostgreSQL over Docker SSH Bastion (`DBGATE_SSH_TEST_PORT` / `DBGATE_SSH_TEST_ENC_KEY`)**: Section 9 of `postgres::tests::live_postgres` is optional and requires an external SSH server forwarding `pg-internal.mvp.test`. Today SSH tunneling is automatically verified by in-process `russh` unit tests (`ssh::tests::*`, `postgres::tests::ssh_tunnel_verify_full_*`, `redis_db::tests::redis_reports_denied_ssh_forward_*`) plus live Docker Redis over in-process SSH (`redis_db::tests::live_redis_ssh`).
2. **Automated UI / Component Rendering & Native OS Integration**: Svelte DOM interactions, native file pickers (`rfd`), macOS AppKit `NSEvent` monitors, and live GitHub Releases OTA downloads are verified via the manual `--keep` matrix above rather than headless browser/GUI automation. During GPUI migration, add `gpui::TestAppContext` tests covering grid editing, Korean IME marked-text handling, FK chooser, and Redis key editors.
