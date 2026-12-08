# Cloud E2EE Playlist Sync (Stage 1) Implementation Plan

> **For agentic workers:** Execute task-by-task using TDD and clean module boundaries.

**Goal:** Enable automatic, no-login, end-to-end encrypted two-way playlist sync between Lume Music Desktop (Windows Rust) and iOS (Expo + UniFFI) using a Sync Key / QR Code and a Cloudflare Workers + D1 relay.

**Architecture:** Split into 3 clean layers:
1. **Sync Core (`crates/lume-storage/src/sync.rs`):** SQLite schema migration (`tracks_updated_at`, `sync_tombstones`, `sync_state`), snapshot export (streaming tracks only), and conflict-safe deterministic merge preserving Desktop `TrackSource::Local` tracks.
2. **Cloud E2EE Client (`crates/lume-providers/src/sync.rs`) + Relay (`sync-relay/`):** 256-bit Sync Key (`lume-sync-v1:<b64(url)>.<b64(key)>`), domain-separated SHA-256 key derivation (`vault_id`, `auth_token`, `enc_key`), AES-256-GCM encryption, and optimistic concurrency (`If-Match: rev` with 409 merge-retry) against a Cloudflare Worker backed by D1 SQLite.
3. **Platform Integration:** UniFFI methods in `crates/lume-ffi`, Windows DPAPI + QR rendering + auto-sync debounce in `crates/lume-ui`, and `expo-camera` in-app QR scanner + Keychain + auto-sync debounce in `mobile/`.

**Tech Stack:** Rust (`rusqlite`, `aes-gcm`, `sha2`, `base64`, `rand`, `reqwest`, `qrcode`), Cloudflare Workers + D1 (TypeScript), UniFFI, React Native / Expo (`expo-camera`, `expo-secure-store`).

**Spec:** [docs/superpowers/specs/2026-12-08-cloud-e2ee-playlist-sync-design.md](../specs/2026-12-08-cloud-e2ee-playlist-sync-design.md)

## Global Constraints
- Sync ONLY playlists, their track lists/ordering, and referenced `Spotify`/`YouTubeMusic` track metadata (Stage 1).
- Never delete Desktop `TrackSource::Local` tracks during remote merge.
- Server stores only opaque ciphertext, `auth_hash`, `rev`, and `updated_at`; constant-time comparison (`crypto.subtle.timingSafeEqual`) for auth checks; bounded request body `<= 1.5 MiB`.
- Debounced auto-push (`3000 ms`) on playlist mutations + auto-sync on app startup / foreground + manual **Sync Now** button.
- Zero breaking changes to existing SQLite databases (`ALTER TABLE` migration guarded by `PRAGMA table_info`).

## Review Focus
- Legacy SQLite DBs with second-granularity `playlists.updated_at` and no `tracks_updated_at` column migrate idempotently without losing tracks.
- Desktop playlist containing mixed `Local` + `Spotify` tracks keeps its `Local` tracks intact after pulling remote changes from iPhone.
- Concurrent additions of Track A (Laptop) and Track B (iPhone) to the same playlist preserve both tracks after merge.
- Deleting a playlist or removing a track on one device propagates via tombstone and is not resurrected by an offline peer, while re-adding strictly later overrides the tombstone.
- Corrupted/wrong Sync Key or tampered ciphertext fails cleanly with a clear error without touching local SQLite state.

---

### Task 1: Rust Sync Core (`crates/lume-storage`)
**Files:**
- Create: `crates/lume-storage/src/sync.rs`
- Modify: `crates/lume-storage/src/schema.sql`, `crates/lume-storage/src/db.rs`, `crates/lume-storage/src/lib.rs`, `crates/lume-storage/src/config.rs`, `crates/lume-storage/src/tokens.rs`

**Interfaces:**
- Produces in `lume_storage`:
  - `SyncSnapshot`, `SyncPlaylistRecord`, `SyncPlaylistItem`, `SyncTombstone`, `SyncStateRecord`, `MergeSummary`
  - `Database::export_sync_snapshot(&self) -> Result<SyncSnapshot, StorageError>`
  - `Database::merge_sync_snapshot(&self, remote: &SyncSnapshot) -> Result<MergeSummary, StorageError>`
  - `Database::get_sync_state(&self) -> Result<SyncStateRecord, StorageError>`
  - `Database::mark_sync_completed(&self, revision: u64, synced_at_ms: i64) -> Result<(), StorageError>`
  - `AppConfig` fields: `sync_enabled: bool`, `sync_relay_url: Option<String>`
  - `TokenStore::save_sync_code(&self, code: &str)` / `load_sync_code(&self)` / `clear_sync_code(&self)` (DPAPI on Windows)

- [ ] Add `sync_tombstones` and `sync_state` tables + idempotent `tracks_updated_at` column migration in `Database::open` / `open_in_memory`.
- [ ] Update playlist mutations in `db.rs` to bump `updated_at` / `tracks_updated_at` (epoch ms), write/clear `sync_tombstones`, and set `local_dirty = 1`.
- [ ] Implement `export_sync_snapshot` and `merge_sync_snapshot` in `crates/lume-storage/src/sync.rs`.
- [ ] Add unit tests covering all 5 Review Focus cases and run `cargo test -p lume-storage`.

### Task 2: Cloud E2EE Sync Client (`crates/lume-providers`)
**Files:**
- Modify: `Cargo.toml`, `crates/lume-providers/Cargo.toml`, `crates/lume-providers/src/lib.rs`
- Create: `crates/lume-providers/src/sync.rs`

**Interfaces:**
- Consumes: `lume_storage::{Database, SyncSnapshot, MergeSummary}`
- Produces in `lume_providers`:
  - `SyncCredentials`, `ParsedSyncCodeInfo`, `CloudSyncReport`
  - `generate_sync_code(relay_url: &str) -> Result<String, CoreError>`
  - `parse_sync_code(code: &str) -> Result<SyncCredentials, CoreError>`
  - `encrypt_snapshot` / `decrypt_snapshot`
  - `CloudSyncClient::sync_now(&self, db: &Database, creds: &SyncCredentials) -> Result<CloudSyncReport, CoreError>`

- [ ] Add `aes-gcm = "0.10"` to workspace `Cargo.toml` and `crates/lume-providers/Cargo.toml`.
- [ ] Implement Sync Code encoding/decoding, SHA-256 domain-separated key derivation, AES-256-GCM envelope with AAD = `vault_id`, and `GET -> merge -> PUT` with `If-Match` & 409 merge-retry.
- [ ] Write unit tests for crypto round-trip, tamper/wrong-key rejection, and mock TCP HTTP server tests for initial push, pull+merge, and 409 conflict retry.
- [ ] Run `cargo test -p lume-providers`.

### Task 3: Cloudflare Workers + D1 Relay (`sync-relay/`)
**Files:**
- Create: `sync-relay/package.json`, `sync-relay/wrangler.jsonc`, `sync-relay/tsconfig.json`, `sync-relay/schema.sql`, `sync-relay/src/index.ts`, `sync-relay/README.md`

**Interfaces:**
- HTTP contract matching `CloudSyncClient`:
  - `GET /health` -> `200 {"ok":true}`
  - `GET /v1/vault/:vaultId` (`Authorization: Bearer <token>`) -> `200 {"rev", "updatedAt", "blob"}` or `404` / `401`
  - `PUT /v1/vault/:vaultId` (`Authorization: Bearer <token>`, `If-Match: <rev>`, JSON `{"blob": "..."}`) -> `200 {"rev", "updatedAt"}` or `409 {"rev", "updatedAt", "blob"}` / `401` / `413`

- [ ] Implement Worker with `compatibility_date = "2026-12-08"`, `observability.enabled = true`, `observability.traces.enabled = true`, bounded streaming body cap (`1.5 MiB`), `crypto.subtle.timingSafeEqual`, and atomic D1 `UPDATE ... WHERE vault_id = ? AND rev = ? AND auth_hash = ?`.
- [ ] Verify TypeScript check / local sanity check.

### Task 4: UniFFI Bridge (`crates/lume-ffi`)
**Files:**
- Modify: `crates/lume-ffi/src/lib.rs`, `mobile/modules/lume-core/index.ts`, `mobile/modules/lume-core/ios/LumeCoreModule.swift`, `mobile/src/types.ts`

**Interfaces:**
- Produces on `LumeFfiCore` & JS `LumeCore`:
  - `generateSyncCode(relayUrl: string): Promise<string>`
  - `parseSyncCode(syncCode: string): Promise<ParsedSyncCodeDto>`
  - `syncPlaylistsCloud(syncCode: string): Promise<CloudSyncReportDto>`

- [ ] Add Rust UniFFI methods in `crates/lume-ffi/src/lib.rs`, Swift bindings in `LumeCoreModule.swift`, and TypeScript wrappers in `mobile/modules/lume-core/index.ts`.
- [ ] Run `cargo check -p lume-ffi`.

### Task 5: Desktop QR & Auto-Sync UI (`crates/lume-ui`)
**Files:**
- Modify: `Cargo.toml`, `crates/lume-ui/Cargo.toml`, `crates/lume-ui/src/views/mod.rs`, `crates/lume-ui/src/views/settings.rs`, `crates/lume-ui/src/app.rs`
- Create: `crates/lume-ui/src/sync_qr.rs` (QR rendering helper so `app.rs` stays modular)

- [ ] Add `qrcode = "0.14"` to `lume-ui`.
- [ ] Implement crisp high-contrast RGBA QR image generation in `crates/lume-ui/src/sync_qr.rs`.
- [ ] Add **Cloud Playlist Sync (E2EE)** card in `settings.rs` (Relay URL input, Generate Sync Key, Link Existing Code, QR code display, Copy Code, Sync Now, Unlink, status).
- [ ] Wire startup auto-sync + 3-second debounced auto-push on all playlist mutations in `app.rs`, storing Sync Code in DPAPI `TokenStore`.
- [ ] Run `cargo test -p lume-ui`.

### Task 6: iOS In-App QR Scanner & Auto-Sync UI (`mobile/`)
**Files:**
- Modify: `mobile/package.json`, `mobile/app.json`, `mobile/src/context/PlayerContext.tsx`, `mobile/app/settings.tsx`
- Create: `mobile/src/services/cloudSync.ts`, `mobile/src/components/QrScannerModal.tsx`

- [ ] Add `expo-camera` to `mobile/package.json` and `NSCameraUsageDescription` / plugin config in `mobile/app.json` (plus `npm install` to update `package-lock.json` cleanly for CI `npm ci`!).
- [ ] Create `mobile/src/services/cloudSync.ts` (Keychain SecureStore + `LumeCore.syncPlaylistsCloud`).
- [ ] Create `mobile/src/components/QrScannerModal.tsx` using `expo-camera` `CameraView` (`barcodeTypes: ['qr']`).
- [ ] Wire Settings card (Scan QR Code, Paste Sync Code, Sync Now, Copy Code, Unlink) + startup/foreground auto-sync + 3-second debounced auto-push after playlist mutations in `PlayerContext.tsx`.
- [ ] Run `npm run typecheck` in `mobile/`.

### Task 7: Full Workspace Verification & Optional Cloudflare Deploy
- [ ] Run `cargo test --workspace` and `npm run typecheck` in `mobile/`.
- [ ] Check Cloudflare account auth and deploy `sync-relay/` (or provide exact 2-command deploy instructions if Cloudflare account isn't signed in yet).
