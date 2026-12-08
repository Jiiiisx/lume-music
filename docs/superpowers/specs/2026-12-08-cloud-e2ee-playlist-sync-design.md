# Lume Music — Cloud E2EE Playlist Sync (No-Login, Sync Key / QR) Design

**Date:** 2026-12-08  
**Status:** Proposed (Awaiting User Approval)  
**Scope:** Stage 1 — Shared Rust Sync Engine + End-to-End Encrypted Cloudflare Workers Relay + Desktop & iOS Pairing/Auto-Sync

---

## 1. Intent & Why

Users manage playlists across both the **Windows Rust Desktop app** (`lume-ui`) and the **sideloaded iOS Expo app** (`mobile/`). Today each device has an isolated local SQLite database (`lume.db`), so adding or reordering songs in a playlist on Desktop does not propagate to iPhone (and vice versa).

We want seamless, automatic two-way playlist synchronization between Laptop and iPhone **without building user accounts, passwords, email verification, or OAuth login**, and **without relying on Apple iCloud/CloudKit** (which is blocked on free Apple ID sideloading profiles).

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **Zero-login pairing:** One device generates a 256-bit Sync Key encoded as a QR code + copyable Sync Code (`lume-sync-v1:...`). The other device pairs by scanning the QR code (in-app camera scanner on iOS) or pasting the Sync Code.
- **Zero-knowledge End-to-End Encryption (E2EE):** All playlist payloads are encrypted client-side with AES-256-GCM before leaving the device. The Cloudflare Worker relay stores only opaque ciphertext and cannot read playlist names or tracks.
- **Synced Data (Stage 1):**
  - Playlists (`playlists` metadata: `id`, `name`, `origin`, `source_url`, `is_editable`, `created_at`, `updated_at`)
  - Playlist track lists and custom ordering (`playlist_tracks`: `track_uid`, `position`, `added_at`)
  - Streaming track metadata referenced by synced playlists (`TrackSource::Spotify` and `TrackSource::YouTubeMusic` rows in `tracks`)
- **Conflict-safe bidirectional merge:** Concurrent edits on Laptop and iPhone merge deterministically without silent data loss or "zombie" deleted tracks/playlists.
- **Automatic UX:**
  - Auto-sync on app startup / foreground (when online).
  - Debounced auto-push (~3 seconds after any playlist mutation: create, rename, delete, add track, remove track, reorder, import).
  - Manual **Sync Now** button and sync status indicator in Settings on both Desktop and iOS.
- **Future-ready for Stage 2 (LAN Sync):** Separate the Rust **Sync Core** (state export, tombstone tracking, deterministic merge) from the **Cloud E2EE Transport**, so a future LAN/Wi-Fi transport can reuse the exact same merge engine.

### Non-Goals (Explicitly Out of Scope for Stage 1)
- Syncing Liked Songs / `local_favorites`, `yt_mappings`, `play_history`, or playback queue/position.
- Transferring local audio files (`.mp3` / `.flac`) or offline audio cache bytes (deferred to optional Stage 2 LAN transport).
- Multi-user sharing, public playlists, or real-time WebSocket presence.
- User accounts, recovery via email, or server-side password resets (if the user loses their Sync Key on all devices, the vault is intentionally unrecoverable — they simply generate a new Sync Key).

### Anti-Goals (Failure Modes to Prevent)
- **Never delete Desktop `TrackSource::Local` tracks inside a playlist** when pulling a synced playlist from iPhone (iPhone never sees local Windows paths, so merge must preserve local-file items on the originating device).
- **Never resurrect deleted playlists or removed tracks** when an older device comes back online (prevented via tombstones).
- **Never corrupt or overwrite concurrent edits** when both devices push at the same time (prevented via optimistic concurrency `If-Match` revision + automatic 409 merge-retry).
- **Never block UI rendering or break offline mode** (all sync I/O is asynchronous, fails gracefully when offline, and retries on next startup or mutation).

---

## 3. Architecture Overview

```mermaid
flowchart LR
    subgraph Desktop["Windows Desktop (lume-ui)"]
        DUI["Settings QR + Auto-Sync"]
        DDB[("SQLite lume.db")]
        DPAPI["DPAPI Sync Key"]
    end

    subgraph SharedRust["Shared Rust Core"]
        SYNC_CORE["lume-storage::sync<br/>Export / Tombstones / Merge"]
        SYNC_NET["lume-providers::sync<br/>HKDF + AES-256-GCM + HTTP"]
    end

    subgraph Cloud["Cloudflare Workers + D1"]
        CFW["sync-relay Worker<br/>GET/PUT /v1/vault/:id"]
        D1[("Cloudflare D1 (SQLite)<br/>Opaque Ciphertext + atomic rev")]
    end

    subgraph iOS["iPhone App (Expo + UniFFI)"]
        MUI["Settings + In-App QR Scanner"]
        FFI["lume-ffi (UniFFI)"]
        MDB[("SQLite lume.db")]
        KC["iOS Keychain (SecureStore)"]
    end

    DUI --> SYNC_NET
    SYNC_NET <--> SYNC_CORE
    SYNC_CORE <--> DDB
    DUI <--> DPAPI

    MUI --> FFI
    FFI --> SYNC_NET
    SYNC_CORE <--> MDB
    MUI <--> KC

    SYNC_NET <-- "HTTPS E2EE Blob + If-Match rev" --> CFW
    CFW <--> D1
```

### Module Boundaries
1. **`crates/lume-storage/src/sync.rs` (Sync Core — pure local SQLite + merge):**
   - Schema migration (idempotent on `Database::open`):
     - Add `tracks_updated_at INTEGER NOT NULL DEFAULT 0` column to `playlists` (via `PRAGMA table_info` check + `ALTER TABLE`).
     - Create `sync_tombstones` table:
       ```sql
       CREATE TABLE IF NOT EXISTS sync_tombstones (
           entity_type TEXT NOT NULL, -- 'playlist' | 'playlist_track'
           entity_key  TEXT NOT NULL, -- '<playlist_id>' or '<playlist_id>:<track_uid>'
           deleted_at  INTEGER NOT NULL, -- epoch ms
           PRIMARY KEY (entity_type, entity_key)
       );
       ```
     - Create `sync_state` singleton table (`id = 1`) storing `last_revision INTEGER NOT NULL DEFAULT 0`, `last_synced_at INTEGER NOT NULL DEFAULT 0`, `local_dirty INTEGER NOT NULL DEFAULT 0`.
   - Update existing playlist mutations in `crates/lume-storage/src/db.rs` (`create_playlist`, `rename_playlist`, `delete_playlist`, `add_track_to_playlist`, `remove_track_from_playlist`, `reorder_playlist_track`, `upsert_imported_playlist`, `upsert_synced_spotify_playlist`) to:
     - Record millisecond timestamps (`updated_at`, `tracks_updated_at`) cleanly.
     - Insert/clear tombstones in `sync_tombstones` on delete/re-add.
     - Mark `sync_state.local_dirty = 1`.
   - Export `SyncSnapshot` (serializable JSON v1) containing only syncable playlists, their non-local track items, referenced streaming track metadata, and tombstones (< 90 days old).
   - Implement `merge_sync_snapshot(&self, remote: &SyncSnapshot) -> Result<MergeSummary, StorageError>` with deterministic conflict resolution.

2. **`crates/lume-providers/src/sync.rs` (Cloud E2EE Client):**
   - Key generation (`32` random bytes via `rand`), Sync Code encode/decode (`lume-sync-v1:<base64url(relay_url)>.<base64url(key_bytes)>`).
   - Domain-separated key derivation using `sha2`:
     - `vault_id = hex(SHA-256("lume-sync-vault-v1:" || raw_key))`
     - `auth_token = base64url(SHA-256("lume-sync-auth-v1:" || raw_key))`
     - `enc_key = SHA-256("lume-sync-enc-v1:" || raw_key)` (32 bytes for AES-256-GCM)
   - Envelope format: `[0x01][12-byte random nonce][AES-256-GCM ciphertext + 16-byte tag]` with AAD = `vault_id.as_bytes()`.
   - Sync protocol (`sync_now(&Database, &SyncCredentials) -> Result<SyncReport, CoreError>`):
     1. `GET {relay_url}/v1/vault/{vault_id}` with `Authorization: Bearer {auth_token}`.
     2. If `200 OK`: decrypt remote blob → `db.merge_sync_snapshot(&remote)`.
     3. Export canonical merged local snapshot; if local changed relative to remote (or remote was `404 Not Found`), encrypt and `PUT {relay_url}/v1/vault/{vault_id}` with `If-Match: {expected_rev}`.
     4. If `409 Conflict`: parse latest remote blob from response body, re-merge, and retry `PUT` (up to 3 attempts).
     5. Persist `last_revision`, `last_synced_at`, and reset `local_dirty = 0`.

3. **`sync-relay/` (Cloudflare Workers + D1 Backend):**
   - Self-contained Worker project (`wrangler.toml`, `package.json`, `schema.sql`, `src/index.ts`, `README.md`).
   - D1 binding: `DB` (single table `vaults(vault_id TEXT PRIMARY KEY, auth_hash TEXT NOT NULL, rev INTEGER NOT NULL, updated_at INTEGER NOT NULL, blob TEXT NOT NULL)`).
   - Why **D1 over KV**: Cloudflare D1 Free Tier provides **100,000 writes/day & 5M reads/day** (vs KV's 1,000 writes/day), **strong consistency** (no 60-second stale reads after editing on Desktop and immediately opening iPhone), and **true atomic compare-and-swap** via `UPDATE vaults SET rev = rev + 1, ... WHERE vault_id = ? AND rev = ? AND auth_hash = ?`.
   - Endpoints:
     - `GET /health` → `200 {"ok":true}`
     - `GET /v1/vault/:vaultId` → verifies `SHA-256(Bearer token) === stored.auth_hash`; returns `{ rev, updatedAt, blob }` or `404`.
     - `PUT /v1/vault/:vaultId` → validates payload size `<= 1.5 MiB`, enforces TOFU `auth_hash` on first insert (`If-Match: 0`) and exact match thereafter, checks atomic `rev` match (returns `409` with `{ rev, updatedAt, blob }` on mismatch), increments `rev`.
   - Zero user database, zero logs of secrets, runs comfortably inside Cloudflare Workers + D1 Free Tier.

4. **`crates/lume-ffi/src/lib.rs` (iOS Bridge):**
   - Add 3 UniFFI methods on `LumeFfiCore`:
     - `generate_sync_code(&self, relay_url: String) -> Result<String, LumeFfiError>`
     - `parse_sync_code_json(&self, sync_code: String) -> Result<String, LumeFfiError>` (validates format & returns `{ relay_url, vault_id_preview }`)
     - `sync_playlists_cloud_json(&self, sync_code: String) -> Result<String, LumeFfiError>` (executes full GET → merge → PUT cycle on SQLite and returns `SyncReport` JSON).

5. **Desktop UI (`crates/lume-ui`):**
   - Persist `sync_relay_url: Option<String>` and `sync_enabled: bool` in `AppConfig` (`config.toml`).
   - Store the Sync Code encrypted at rest with Windows DPAPI in `%APPDATA%\LumeMusic\sync_code.bin` (reusing `lume-storage`'s DPAPI helpers).
   - Render QR code in `Settings -> Cloud Playlist Sync (E2EE)` using `qrcode` crate converted to an `iced::widget::image::Handle` (high-contrast quiet-zone white card so iPhone cameras lock on instantly even over dark acrylic glass!).
   - Provide: Relay URL input, **Generate Sync Key**, **Link Existing Code** input, **Copy Code**, **Sync Now**, last sync status/timestamp, and **Unlink**.
   - Auto-sync lifecycle:
     - Trigger background sync once on startup (when enabled).
     - Schedule a 3-second debounced background sync after any playlist mutation (`CreatePlaylist`, `RenamePlaylist`, `DeletePlaylist`, `AddTrackToPlaylist`, `RemoveTrackFromPlaylist`, `ReorderPlaylistTrack`, `ImportPlaylistUrl`, `ImportExportifyCsv`).

6. **iOS UI (`mobile/`):**
   - Add `expo-camera` to `mobile/package.json` and configure `NSCameraUsageDescription` in `mobile/app.json`.
   - Store Sync Code in `expo-secure-store` (`lume.sync.code`).
   - Add `mobile/src/services/cloudSync.ts` wrapping `LumeCore.syncPlaylistsCloud` + SecureStore.
   - Add **Cloud Playlist Sync (E2EE)** panel in `mobile/app/settings.tsx`:
     - **Scan QR Code** button → opens full-screen modal with `CameraView` (`barcodeTypes: ['qr']`), automatically validates `lume-sync-v1:...`, saves to Keychain, triggers initial sync, and refreshes library state.
     - **Paste Sync Code** input + **Connect** fallback.
     - Connected state: status badge, last synced time, **Sync Now** button, **Copy Sync Code**, and **Unlink**.
   - Auto-sync lifecycle in `PlayerContext.tsx`:
     - Auto-sync on mount and when app returns to foreground (`AppState` `'active'`), skipped cleanly when `isOfflineMode` is true.
     - 3-second debounced auto-push after any playlist mutation, followed by `refreshLibraryState()` when remote changes are merged.

---

## 4. Merge Rules & Edge Cases

| Scenario | Resolution Rule |
|---|---|
| Playlist exists only on Device A | Created on Device B unless `sync_tombstones('playlist', id).deleted_at >= playlist.updated_at`. |
| Playlist deleted on Device A while Device B was offline | `deleted_at` tombstone propagates; if `deleted_at >= remote.updated_at`, playlist is deleted on Device B. |
| Playlist renamed on both devices offline | Higher `playlist.updated_at` wins (LWW). |
| Device A adds Track X, Device B adds Track Y to same playlist offline | Base order comes from the side with higher `tracks_updated_at`; tracks present only on the other side whose `added_at > winning_side_removal_ts` are appended in their relative order so **neither addition is lost**. |
| Device A removes Track X from playlist | Recorded in `sync_tombstones('playlist_track', '<pl_id>:<track_uid>')` with `deleted_at`; Device B drops Track X on merge unless Device B re-added it strictly *after* `deleted_at`. |
| Device A reorders tracks in playlist | Higher `tracks_updated_at` wins the canonical order. |
| Playlist on Desktop contains `TrackSource::Local` files | Local tracks are omitted from the cloud payload; during merge on Desktop, existing local tracks in that playlist are preserved rather than deleted. |
| Duplicate tracks in a playlist | Sync items preserve multiplicity by `(track_uid, added_at)` pair while deduplicating identical `(track_uid, added_at)` entries across devices. |
| Both devices push at the same second | Cloudflare Worker compares `If-Match` against stored `rev`, returns `409 Conflict` with latest blob; losing client merges and retries automatically. |
| Existing playlists before upgrade | First export uses existing `playlists.updated_at` (converted to ms if stored in seconds, i.e. `< 10_000_000_000` × 1000) so legacy playlists sync smoothly on first run. |

---

## 5. Builder Calls & Defaults

The following sensible defaults are chosen unless you want them changed:
- **Relay URL default:** Configurable in Desktop Settings before generating the QR code (so once you deploy `sync-relay` to `https://lume-sync.<your-subdomain>.workers.dev`, that URL gets embedded inside the QR code automatically — iPhone never needs to type the URL!).
- **Debounce window:** `3000 ms` after playlist edits; coalesces rapid multi-track additions into a single network round-trip.
- **Tombstone retention:** `90 days` (pruned during export so payloads stay compact).
- **Timestamp normalization:** Sync engine uses Unix epoch **milliseconds** (`i64`) internally to avoid 1-second ties on rapid edits; legacy second-based `updated_at` values in existing SQLite rows are normalized cleanly.
- **Payload size & compression:** JSON for ~1,000 tracks is ~100–150 KB (well under Cloudflare D1's 1–2 MB row limit). If a library ever grows past 5,000+ synced playlist tracks, gzip-before-encrypt can be added via envelope version `0x02` without breaking existing clients.

---

## 6. Verification Plan

1. **Rust Unit Tests (`lume-storage` & `lume-providers`):**
   - Schema migration on existing pre-sync SQLite DB.
   - Bidirectional merge tests: concurrent additions to same playlist, playlist deletion tombstone vs edit, track removal tombstone vs re-add, reorder precedence, preservation of Desktop `TrackSource::Local` tracks during merge.
   - Crypto round-trip: Sync Code encode/decode, wrong key decryption failure, tampered ciphertext/AAD rejection.
   - Mock HTTP server test for full `GET → merge → PUT` and `409 Conflict → re-merge → retry PUT`.
2. **Cloudflare Worker Verification (`sync-relay/`):**
   - Local unit/integration checks for `GET`, `PUT`, `401` wrong token, `409` revision mismatch, and `413` oversized payload.
3. **Desktop & iOS Checks:**
   - `cargo test --workspace` + `cargo build --release -p lume-ui`
   - `mobile`: `npm run typecheck` (`tsc --noEmit`) + verify `expo-camera` config in `app.json` for GitHub Actions iOS build.
