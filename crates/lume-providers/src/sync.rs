use std::io::{Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use base64::Engine;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use lume_core::CoreError;
use lume_storage::{Database, MergeSummary, SyncSnapshot};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// URI/code prefix embedded into QR codes and copyable sync codes.
pub const SYNC_CODE_PREFIX: &str = "lume-sync-v1:";

const ENVELOPE_VERSION_V1: u8 = 1;
const ENVELOPE_VERSION_V2_GZIP: u8 = 2;
const MAX_DECOMPRESSED_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const MAX_CONFLICT_RETRIES: usize = 3;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn sha256_domain(domain: &[u8], raw_key: &[u8; KEY_LEN]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(raw_key);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn normalize_relay_url(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(CoreError::InvalidInput("Sync relay URL cannot be empty".into()));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| CoreError::InvalidInput(format!("Invalid sync relay URL: {e}")))?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err(CoreError::InvalidInput(
            "Sync relay URL must use http:// or https:// with a valid host".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Derived zero-knowledge credentials parsed from a `lume-sync-v1:...` Sync Code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCredentials {
    pub relay_url: String,
    pub vault_id: String,
    pub auth_token: String,
    enc_key: [u8; 32],
}

impl SyncCredentials {
    fn from_parts(relay_url: String, raw_key: [u8; KEY_LEN]) -> Self {
        let vault_id = hex_lower(&sha256_domain(b"lume-sync-vault-v1:", &raw_key));
        let auth_token = BASE64_URL.encode(sha256_domain(b"lume-sync-auth-v1:", &raw_key));
        let enc_key = sha256_domain(b"lume-sync-enc-v1:", &raw_key);
        Self {
            relay_url,
            vault_id,
            auth_token,
            enc_key,
        }
    }

    pub fn summary(&self) -> ParsedSyncCodeInfo {
        let preview = if self.vault_id.len() >= 12 {
            format!(
                "{}...{}",
                &self.vault_id[..6],
                &self.vault_id[self.vault_id.len() - 4..]
            )
        } else {
            self.vault_id.clone()
        };
        ParsedSyncCodeInfo {
            relay_url: self.relay_url.clone(),
            vault_id_preview: preview,
        }
    }
}

/// Non-secret summary returned when validating a Sync Code in Desktop/iOS UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSyncCodeInfo {
    pub relay_url: String,
    pub vault_id_preview: String,
}

/// Result returned after a completed cloud playlist sync round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSyncReport {
    pub revision: u64,
    pub synced_at_ms: i64,
    pub pulled: bool,
    pub pushed: bool,
    pub playlists_added: usize,
    pub playlists_updated: usize,
    pub playlists_deleted: usize,
    pub tracks_upserted: usize,
    pub local_changed: bool,
}

/// Sync reconciliation mode between this device and the E2EE cloud vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudSyncMode {
    /// Bidirectional merge with Smart Auto-Dedup (default for everyday sync).
    #[default]
    Merge,
    /// Authoritative pull: replaces local playlists to match the cloud vault 1:1
    /// while preserving `tracks` and `offline_tracks` (safe for downloaded audio).
    PullReplace,
    /// Authoritative push: overwrites the cloud vault with this device's current playlists
    /// and tombstones obsolete remote entries so peers converge cleanly.
    ForcePush,
}

impl CloudSyncMode {
    pub fn parse_str(raw: &str) -> Result<Self, CoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "merge" => Ok(Self::Merge),
            "pull_replace" | "replace_local" | "follow_cloud" => Ok(Self::PullReplace),
            "force_push" | "overwrite_cloud" => Ok(Self::ForcePush),
            other => Err(CoreError::InvalidInput(format!(
                "Unsupported cloud sync mode '{other}' (expected merge, pull_replace, or force_push)"
            ))),
        }
    }
}

/// Generates a fresh 256-bit cryptographically random Sync Code embedding `relay_url`.
/// Format: `lume-sync-v1:<base64url(relay_url)>.<base64url(32_random_bytes)>`
pub fn generate_sync_code(relay_url: &str) -> Result<String, CoreError> {
    let clean_url = normalize_relay_url(relay_url)?;
    let mut raw_key = [0u8; KEY_LEN];
    OsRng.fill_bytes(&mut raw_key);
    let url_b64 = BASE64_URL.encode(clean_url.as_bytes());
    let key_b64 = BASE64_URL.encode(raw_key);
    Ok(format!("{SYNC_CODE_PREFIX}{url_b64}.{key_b64}"))
}

/// Parses and validates a `lume-sync-v1:...` Sync Code, deriving `vault_id`, `auth_token`,
/// and the AES-256-GCM encryption key locally.
pub fn parse_sync_code(code: &str) -> Result<SyncCredentials, CoreError> {
    let trimmed = code.trim();
    let body = trimmed.strip_prefix(SYNC_CODE_PREFIX).ok_or_else(|| {
        CoreError::InvalidInput("Invalid Sync Code format (must start with lume-sync-v1:)".into())
    })?;
    let (url_b64, key_b64) = body.split_once('.').ok_or_else(|| {
        CoreError::InvalidInput("Malformed Sync Code (missing separator)".into())
    })?;

    let url_bytes = BASE64_URL
        .decode(url_b64)
        .map_err(|_| CoreError::InvalidInput("Malformed relay URL in Sync Code".into()))?;
    let url_str = String::from_utf8(url_bytes)
        .map_err(|_| CoreError::InvalidInput("Invalid UTF-8 relay URL in Sync Code".into()))?;
    let relay_url = normalize_relay_url(&url_str)?;

    let key_bytes = BASE64_URL
        .decode(key_b64)
        .map_err(|_| CoreError::InvalidInput("Malformed encryption key in Sync Code".into()))?;
    if key_bytes.len() != KEY_LEN {
        return Err(CoreError::InvalidInput(format!(
            "Invalid Sync Key length (expected {KEY_LEN} bytes, got {})",
            key_bytes.len()
        )));
    }
    let mut raw_key = [0u8; KEY_LEN];
    raw_key.copy_from_slice(&key_bytes);

    Ok(SyncCredentials::from_parts(relay_url, raw_key))
}

/// Encrypts a `SyncSnapshot` using AES-256-GCM with random 96-bit nonce and `vault_id` as AAD.
///
/// Uses gzip compression (`ENVELOPE_VERSION_V2_GZIP`) whenever it shrinks the payload — cutting
/// encrypted cloud-sync bandwidth by ~70–85% while keeping `decrypt_snapshot` 100% compatible with
/// legacy uncompressed v1 vaults.
pub fn encrypt_snapshot(
    snapshot: &SyncSnapshot,
    creds: &SyncCredentials,
) -> Result<String, CoreError> {
    let raw_json = serde_json::to_vec(snapshot)
        .map_err(|e| CoreError::Storage(format!("Sync snapshot serialize error: {e}")))?;

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    let (version, payload_bytes) = if encoder.write_all(&raw_json).is_ok() {
        match encoder.finish() {
            Ok(compressed) if compressed.len() < raw_json.len() => {
                (ENVELOPE_VERSION_V2_GZIP, compressed)
            }
            _ => (ENVELOPE_VERSION_V1, raw_json),
        }
    } else {
        (ENVELOPE_VERSION_V1, raw_json)
    };

    let cipher = Aes256Gcm::new_from_slice(&creds.enc_key)
        .map_err(|_| CoreError::InvalidInput("Failed to initialize AES-256-GCM cipher".into()))?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &payload_bytes,
                aad: creds.vault_id.as_bytes(),
            },
        )
        .map_err(|_| CoreError::Storage("Failed to encrypt sync snapshot".into()))?;

    let mut envelope = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    envelope.push(version);
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&ciphertext);
    Ok(BASE64_STD.encode(envelope))
}

/// Decrypts and authenticates an AES-256-GCM vault blob (v1 raw JSON or v2 gzipped JSON)
/// back into a `SyncSnapshot`.
pub fn decrypt_snapshot(
    blob_b64: &str,
    creds: &SyncCredentials,
) -> Result<SyncSnapshot, CoreError> {
    let envelope = BASE64_STD
        .decode(blob_b64.trim())
        .map_err(|_| CoreError::InvalidInput("Corrupted base64 sync payload".into()))?;
    if envelope.len() <= 1 + NONCE_LEN {
        return Err(CoreError::InvalidInput("Truncated sync payload".into()));
    }
    let version = envelope[0];
    if version != ENVELOPE_VERSION_V1 && version != ENVELOPE_VERSION_V2_GZIP {
        return Err(CoreError::InvalidInput(format!(
            "Unsupported sync envelope version: {version}"
        )));
    }

    let nonce = Nonce::from_slice(&envelope[1..1 + NONCE_LEN]);
    let ciphertext = &envelope[1 + NONCE_LEN..];

    let cipher = Aes256Gcm::new_from_slice(&creds.enc_key)
        .map_err(|_| CoreError::InvalidInput("Failed to initialize AES-256-GCM cipher".into()))?;
    let plaintext = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: creds.vault_id.as_bytes(),
            },
        )
        .map_err(|_| {
            CoreError::InvalidInput(
                "Unable to decrypt cloud vault — Sync Key does not match or payload was tampered."
                    .into(),
            )
        })?;

    let json_bytes = if version == ENVELOPE_VERSION_V2_GZIP {
        let mut decoder =
            GzDecoder::new(plaintext.as_slice()).take(MAX_DECOMPRESSED_SNAPSHOT_BYTES + 1);
        let mut decompressed = Vec::new();
        decoder
            .read_to_end(&mut decompressed)
            .map_err(|e| CoreError::Storage(format!("Failed to decompress sync snapshot: {e}")))?;
        if (decompressed.len() as u64) > MAX_DECOMPRESSED_SNAPSHOT_BYTES {
            return Err(CoreError::InvalidInput(
                "Decompressed sync snapshot exceeds safety limit".into(),
            ));
        }
        decompressed
    } else {
        plaintext
    };

    serde_json::from_slice(&json_bytes)
        .map_err(|e| CoreError::Storage(format!("Invalid decrypted sync snapshot JSON: {e}")))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultGetResponse {
    rev: u64,
    #[serde(default)]
    blob: String,
}

#[derive(Debug, Serialize)]
struct VaultPutRequest {
    blob: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultPutResponse {
    rev: u64,
}

/// HTTP client for Lume Music's zero-knowledge E2EE Cloudflare Workers + D1 relay.
#[derive(Debug, Clone)]
pub struct CloudSyncClient {
    http: Client,
}

impl Default for CloudSyncClient {
    fn default() -> Self {
        Self::new()
    }
}

enum VaultFetchResult {
    NotFound,
    NotModified { rev: u64 },
    Found { rev: u64, blob: String },
}

enum VaultPutResult {
    Ok(u64),
    Conflict { rev: u64, blob: String },
}

impl CloudSyncClient {
    pub fn new() -> Self {
        let http = Client::builder()
            .user_agent("LumeMusic-Sync/1.0")
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { http }
    }

    async fn fetch_vault(
        &self,
        vault_url: &str,
        auth_header: &str,
        if_none_match_rev: Option<u64>,
    ) -> Result<VaultFetchResult, CoreError> {
        let mut req = self.http.get(vault_url).header("Authorization", auth_header);
        if let Some(rev) = if_none_match_rev.filter(|&r| r > 0) {
            req = req.header("If-None-Match", format!("\"{rev}\""));
        }

        let get_resp = req
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("Cloud sync GET failed: {e}")))?;

        match get_resp.status() {
            StatusCode::NOT_FOUND => Ok(VaultFetchResult::NotFound),
            StatusCode::NOT_MODIFIED => {
                let etag_rev = get_resp
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| {
                        s.trim()
                            .trim_start_matches("W/")
                            .trim_matches('"')
                            .parse::<u64>()
                            .ok()
                    })
                    .or(if_none_match_rev)
                    .unwrap_or(0);
                Ok(VaultFetchResult::NotModified { rev: etag_rev })
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(CoreError::InvalidInput(
                "Sync relay rejected authorization token — check your Sync Code.".into(),
            )),
            status if !status.is_success() => {
                let body = get_resp.text().await.unwrap_or_default();
                Err(CoreError::Network(format!(
                    "Cloud sync GET returned {status}: {body}"
                )))
            }
            _ => {
                let payload: VaultGetResponse = get_resp
                    .json()
                    .await
                    .map_err(|e| CoreError::Network(format!("Invalid vault GET JSON: {e}")))?;
                Ok(VaultFetchResult::Found {
                    rev: payload.rev,
                    blob: payload.blob,
                })
            }
        }
    }

    async fn put_vault(
        &self,
        vault_url: &str,
        auth_header: &str,
        expected_rev: u64,
        encrypted_blob: String,
    ) -> Result<VaultPutResult, CoreError> {
        let put_resp = self
            .http
            .put(vault_url)
            .header("Authorization", auth_header)
            .header("If-Match", expected_rev.to_string())
            .json(&VaultPutRequest {
                blob: encrypted_blob,
            })
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("Cloud sync PUT failed: {e}")))?;

        match put_resp.status() {
            status if status.is_success() => {
                let res: VaultPutResponse = put_resp.json().await.map_err(|e| {
                    CoreError::Network(format!("Invalid vault PUT response JSON: {e}"))
                })?;
                Ok(VaultPutResult::Ok(res.rev))
            }
            StatusCode::CONFLICT => {
                let conflict: VaultGetResponse = put_resp
                    .json()
                    .await
                    .map_err(|e| CoreError::Network(format!("Invalid 409 conflict JSON: {e}")))?;
                Ok(VaultPutResult::Conflict {
                    rev: conflict.rev,
                    blob: conflict.blob,
                })
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(CoreError::InvalidInput(
                "Sync relay rejected write token — check your Sync Code.".into(),
            )),
            StatusCode::PAYLOAD_TOO_LARGE => Err(CoreError::InvalidInput(
                "Playlist sync snapshot exceeds relay size limit (1.5 MiB).".into(),
            )),
            status => {
                let body = put_resp.text().await.unwrap_or_default();
                Err(CoreError::Network(format!(
                    "Cloud sync PUT returned {status}: {body}"
                )))
            }
        }
    }

    /// `Send`-safe wrapper around `sync_with_mode` defaulting to bidirectional `CloudSyncMode::Merge`.
    pub async fn sync_now_path(
        &self,
        db_path: &std::path::Path,
        creds: &SyncCredentials,
    ) -> Result<CloudSyncReport, CoreError> {
        self.sync_with_mode_path(db_path, creds, CloudSyncMode::Merge)
            .await
    }

    /// `Send`-safe cloud sync with explicit `CloudSyncMode` (`Merge`, `PullReplace`, `ForcePush`):
    /// opens the WAL SQLite database per step inside `spawn_blocking` so `!Sync` `rusqlite::Connection`
    /// is never held across an `.await` point.
    pub async fn sync_with_mode_path(
        &self,
        db_path: &std::path::Path,
        creds: &SyncCredentials,
        mode: CloudSyncMode,
    ) -> Result<CloudSyncReport, CoreError> {
        let vault_url = format!("{}/v1/vault/{}", creds.relay_url, creds.vault_id);
        let auth_header = format!("Bearer {}", creds.auth_token);

        let if_none_match_rev = if mode == CloudSyncMode::Merge {
            let path_buf = db_path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                Database::open(&path_buf)
                    .ok()
                    .and_then(|db| db.get_sync_state().ok())
                    .filter(|st| st.last_revision > 0 && !st.local_dirty)
                    .map(|st| st.last_revision)
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };

        let fetch = self
            .fetch_vault(&vault_url, &auth_header, if_none_match_rev)
            .await?;

        let mut expected_rev: u64;
        let mut pulled = false;
        let mut total_merge = MergeSummary::default();
        let needs_push: bool;

        match (mode, fetch) {
            (_, VaultFetchResult::NotModified { rev }) => {
                let synced_at_ms = now_epoch_ms();
                let path_buf = db_path.to_path_buf();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(db) = Database::open(&path_buf) {
                        let _ = db.mark_sync_completed(rev, synced_at_ms);
                    }
                })
                .await;
                return Ok(CloudSyncReport {
                    revision: rev,
                    synced_at_ms,
                    pulled: false,
                    pushed: false,
                    playlists_added: 0,
                    playlists_updated: 0,
                    playlists_deleted: 0,
                    tracks_upserted: 0,
                    local_changed: false,
                });
            }
            (CloudSyncMode::PullReplace, VaultFetchResult::NotFound) => {
                return Err(CoreError::InvalidInput(
                    "Cloud vault is still empty — run Sync Now on your PC first before replacing local playlists."
                        .into(),
                ));
            }
            (CloudSyncMode::PullReplace, VaultFetchResult::Found { rev, blob }) => {
                if blob.trim().is_empty() {
                    return Err(CoreError::InvalidInput(
                        "Cloud vault has no playlist snapshot yet — run Sync Now on your PC first."
                            .into(),
                    ));
                }
                let remote_snapshot = decrypt_snapshot(&blob, creds)?;
                let path_buf = db_path.to_path_buf();
                let replaced =
                    tokio::task::spawn_blocking(move || -> Result<MergeSummary, CoreError> {
                        let db = Database::open(&path_buf)
                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                        db.replace_with_sync_snapshot(&remote_snapshot)
                            .map_err(|e| CoreError::Storage(e.to_string()))
                    })
                    .await
                    .map_err(|e| CoreError::Storage(e.to_string()))??;
                expected_rev = rev;
                pulled = true;
                total_merge = replaced;
                needs_push = false;
            }
            (CloudSyncMode::ForcePush, VaultFetchResult::NotFound) => {
                expected_rev = 0;
                needs_push = true;
            }
            (CloudSyncMode::ForcePush, VaultFetchResult::Found { rev, blob }) => {
                expected_rev = rev;
                if !blob.trim().is_empty() {
                    let remote_snapshot = decrypt_snapshot(&blob, creds)?;
                    let path_buf = db_path.to_path_buf();
                    tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                        let db = Database::open(&path_buf)
                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                        db.record_tombstones_for_removed_remote_entries(&remote_snapshot)
                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                        Ok(())
                    })
                    .await
                    .map_err(|e| CoreError::Storage(e.to_string()))??;
                }
                needs_push = true;
            }
            (CloudSyncMode::Merge, VaultFetchResult::NotFound) => {
                expected_rev = 0;
                needs_push = true;
            }
            (CloudSyncMode::Merge, VaultFetchResult::Found { rev, blob }) => {
                expected_rev = rev;
                if !blob.trim().is_empty() {
                    let remote_snapshot = decrypt_snapshot(&blob, creds)?;
                    let path_buf = db_path.to_path_buf();
                    let merged =
                        tokio::task::spawn_blocking(move || -> Result<MergeSummary, CoreError> {
                            let db = Database::open(&path_buf)
                                .map_err(|e| CoreError::Storage(e.to_string()))?;
                            db.merge_sync_snapshot(&remote_snapshot)
                                .map_err(|e| CoreError::Storage(e.to_string()))
                        })
                        .await
                        .map_err(|e| CoreError::Storage(e.to_string()))??;
                    pulled = true;
                    needs_push = merged.remote_needs_push;
                    total_merge = merged;
                } else {
                    needs_push = true;
                }
            }
        }

        let mut final_rev = expected_rev;
        let mut pushed = false;

        if needs_push {
            for attempt in 0..MAX_CONFLICT_RETRIES {
                let path_buf = db_path.to_path_buf();
                let local_snapshot =
                    tokio::task::spawn_blocking(move || -> Result<SyncSnapshot, CoreError> {
                        let db = Database::open(&path_buf)
                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                        db.export_sync_snapshot()
                            .map_err(|e| CoreError::Storage(e.to_string()))
                    })
                    .await
                    .map_err(|e| CoreError::Storage(e.to_string()))??;
                let encrypted_blob = encrypt_snapshot(&local_snapshot, creds)?;

                match self
                    .put_vault(&vault_url, &auth_header, expected_rev, encrypted_blob)
                    .await?
                {
                    VaultPutResult::Ok(rev) => {
                        final_rev = rev;
                        pushed = true;
                        break;
                    }
                    VaultPutResult::Conflict { rev, blob } => {
                        expected_rev = rev;
                        if !blob.trim().is_empty() {
                            let latest_remote = decrypt_snapshot(&blob, creds)?;
                            let path_buf = db_path.to_path_buf();
                            if mode == CloudSyncMode::ForcePush {
                                tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                                    let db = Database::open(&path_buf)
                                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                                    db.record_tombstones_for_removed_remote_entries(&latest_remote)
                                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                                    Ok(())
                                })
                                .await
                                .map_err(|e| CoreError::Storage(e.to_string()))??;
                            } else {
                                let merged = tokio::task::spawn_blocking(
                                    move || -> Result<MergeSummary, CoreError> {
                                        let db = Database::open(&path_buf)
                                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                                        db.merge_sync_snapshot(&latest_remote)
                                            .map_err(|e| CoreError::Storage(e.to_string()))
                                    },
                                )
                                .await
                                .map_err(|e| CoreError::Storage(e.to_string()))??;
                                pulled = true;
                                total_merge.playlists_added += merged.playlists_added;
                                total_merge.playlists_updated += merged.playlists_updated;
                                total_merge.playlists_deleted += merged.playlists_deleted;
                                total_merge.tracks_upserted += merged.tracks_upserted;
                                total_merge.local_changed |= merged.local_changed;
                                if !merged.remote_needs_push {
                                    final_rev = expected_rev;
                                    pushed = false;
                                    break;
                                }
                            }
                        }
                        if attempt + 1 == MAX_CONFLICT_RETRIES {
                            return Err(CoreError::Network(
                                "Cloud sync conflict persisted after retries; try syncing again."
                                    .into(),
                            ));
                        }
                    }
                }
            }
        }

        let synced_at_ms = now_epoch_ms();
        let path_buf = db_path.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let db = Database::open(&path_buf).map_err(|e| CoreError::Storage(e.to_string()))?;
            db.mark_sync_completed(final_rev, synced_at_ms)
                .map_err(|e| CoreError::Storage(e.to_string()))
        })
        .await
        .map_err(|e| CoreError::Storage(e.to_string()))??;

        Ok(CloudSyncReport {
            revision: final_rev,
            synced_at_ms,
            pulled,
            pushed,
            playlists_added: total_merge.playlists_added,
            playlists_updated: total_merge.playlists_updated,
            playlists_deleted: total_merge.playlists_deleted,
            tracks_upserted: total_merge.tracks_upserted,
            local_changed: total_merge.local_changed,
        })
    }

    /// Executes a complete bidirectional E2EE playlist sync (`CloudSyncMode::Merge`).
    pub async fn sync_now(
        &self,
        db: &Database,
        creds: &SyncCredentials,
    ) -> Result<CloudSyncReport, CoreError> {
        self.sync_with_mode(db, creds, CloudSyncMode::Merge).await
    }

    /// Executes an E2EE playlist sync against an open `Database` handle with explicit `CloudSyncMode`.
    pub async fn sync_with_mode(
        &self,
        db: &Database,
        creds: &SyncCredentials,
        mode: CloudSyncMode,
    ) -> Result<CloudSyncReport, CoreError> {
        let vault_url = format!("{}/v1/vault/{}", creds.relay_url, creds.vault_id);
        let auth_header = format!("Bearer {}", creds.auth_token);

        let if_none_match_rev = if mode == CloudSyncMode::Merge {
            db.get_sync_state()
                .ok()
                .filter(|st| st.last_revision > 0 && !st.local_dirty)
                .map(|st| st.last_revision)
        } else {
            None
        };

        let fetch = self
            .fetch_vault(&vault_url, &auth_header, if_none_match_rev)
            .await?;

        let mut expected_rev: u64;
        let mut pulled = false;
        let mut total_merge = MergeSummary::default();
        let needs_push: bool;

        match (mode, fetch) {
            (_, VaultFetchResult::NotModified { rev }) => {
                let synced_at_ms = now_epoch_ms();
                let _ = db.mark_sync_completed(rev, synced_at_ms);
                return Ok(CloudSyncReport {
                    revision: rev,
                    synced_at_ms,
                    pulled: false,
                    pushed: false,
                    playlists_added: 0,
                    playlists_updated: 0,
                    playlists_deleted: 0,
                    tracks_upserted: 0,
                    local_changed: false,
                });
            }
            (CloudSyncMode::PullReplace, VaultFetchResult::NotFound) => {
                return Err(CoreError::InvalidInput(
                    "Cloud vault is still empty — run Sync Now on your PC first before replacing local playlists."
                        .into(),
                ));
            }
            (CloudSyncMode::PullReplace, VaultFetchResult::Found { rev, blob }) => {
                if blob.trim().is_empty() {
                    return Err(CoreError::InvalidInput(
                        "Cloud vault has no playlist snapshot yet — run Sync Now on your PC first."
                            .into(),
                    ));
                }
                let remote_snapshot = decrypt_snapshot(&blob, creds)?;
                let replaced = db
                    .replace_with_sync_snapshot(&remote_snapshot)
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                expected_rev = rev;
                pulled = true;
                total_merge = replaced;
                needs_push = false;
            }
            (CloudSyncMode::ForcePush, VaultFetchResult::NotFound) => {
                expected_rev = 0;
                needs_push = true;
            }
            (CloudSyncMode::ForcePush, VaultFetchResult::Found { rev, blob }) => {
                expected_rev = rev;
                if !blob.trim().is_empty() {
                    let remote_snapshot = decrypt_snapshot(&blob, creds)?;
                    db.record_tombstones_for_removed_remote_entries(&remote_snapshot)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                }
                needs_push = true;
            }
            (CloudSyncMode::Merge, VaultFetchResult::NotFound) => {
                expected_rev = 0;
                needs_push = true;
            }
            (CloudSyncMode::Merge, VaultFetchResult::Found { rev, blob }) => {
                expected_rev = rev;
                if !blob.trim().is_empty() {
                    let remote_snapshot = decrypt_snapshot(&blob, creds)?;
                    let merged = db
                        .merge_sync_snapshot(&remote_snapshot)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    pulled = true;
                    needs_push = merged.remote_needs_push;
                    total_merge = merged;
                } else {
                    needs_push = true;
                }
            }
        }

        let mut final_rev = expected_rev;
        let mut pushed = false;

        if needs_push {
            for attempt in 0..MAX_CONFLICT_RETRIES {
                let local_snapshot = db
                    .export_sync_snapshot()
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let encrypted_blob = encrypt_snapshot(&local_snapshot, creds)?;

                match self
                    .put_vault(&vault_url, &auth_header, expected_rev, encrypted_blob)
                    .await?
                {
                    VaultPutResult::Ok(rev) => {
                        final_rev = rev;
                        pushed = true;
                        break;
                    }
                    VaultPutResult::Conflict { rev, blob } => {
                        expected_rev = rev;
                        if !blob.trim().is_empty() {
                            let latest_remote = decrypt_snapshot(&blob, creds)?;
                            if mode == CloudSyncMode::ForcePush {
                                db.record_tombstones_for_removed_remote_entries(&latest_remote)
                                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                            } else {
                                let merged = db
                                    .merge_sync_snapshot(&latest_remote)
                                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                                pulled = true;
                                total_merge.playlists_added += merged.playlists_added;
                                total_merge.playlists_updated += merged.playlists_updated;
                                total_merge.playlists_deleted += merged.playlists_deleted;
                                total_merge.tracks_upserted += merged.tracks_upserted;
                                total_merge.local_changed |= merged.local_changed;
                                if !merged.remote_needs_push {
                                    final_rev = expected_rev;
                                    pushed = false;
                                    break;
                                }
                            }
                        }
                        if attempt + 1 == MAX_CONFLICT_RETRIES {
                            return Err(CoreError::Network(
                                "Cloud sync conflict persisted after retries; try syncing again."
                                    .into(),
                            ));
                        }
                    }
                }
            }
        }

        let synced_at_ms = now_epoch_ms();
        db.mark_sync_completed(final_rev, synced_at_ms)
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        Ok(CloudSyncReport {
            revision: final_rev,
            synced_at_ms,
            pulled,
            pushed,
            playlists_added: total_merge.playlists_added,
            playlists_updated: total_merge.playlists_updated,
            playlists_deleted: total_merge.playlists_deleted,
            tracks_upserted: total_merge.tracks_upserted,
            local_changed: total_merge.local_changed,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use lume_core::{Track, TrackSource};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    fn sample_track(id: &str, title: &str) -> Track {
        let source = TrackSource::Spotify { id: id.into() };
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration_ms: 210_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    #[test]
    fn sync_code_generate_and_parse_round_trip() {
        let code = generate_sync_code("https://lume-sync.example.workers.dev/").unwrap();
        assert!(code.starts_with(SYNC_CODE_PREFIX));

        let creds = parse_sync_code(&code).unwrap();
        assert_eq!(creds.relay_url, "https://lume-sync.example.workers.dev");
        assert_eq!(creds.vault_id.len(), 64);
        assert!(!creds.auth_token.is_empty());

        // Deterministic derivation for same sync code.
        let creds2 = parse_sync_code(&code).unwrap();
        assert_eq!(creds, creds2);

        // Invalid prefixes & URLs rejected.
        assert!(parse_sync_code("bad-prefix:abc.def").is_err());
        assert!(generate_sync_code("ftp://invalid.host").is_err());
    }

    #[test]
    fn encrypt_decrypt_round_trip_and_rejects_wrong_key_or_tamper() {
        let db = Database::open_in_memory().unwrap();
        let tr = sample_track("s1", "Midnight City");
        db.upsert_track(&tr, None).unwrap();
        let pl = db.create_playlist("Night Drive").unwrap();
        db.add_track_to_playlist(&pl.id, &tr.uid).unwrap();
        let snap = db.export_sync_snapshot().unwrap();

        let code1 = generate_sync_code("https://relay.example.com").unwrap();
        let code2 = generate_sync_code("https://relay.example.com").unwrap();
        let creds1 = parse_sync_code(&code1).unwrap();
        let creds2 = parse_sync_code(&code2).unwrap();

        let encrypted = encrypt_snapshot(&snap, &creds1).unwrap();
        assert!(!encrypted.contains("Night Drive"));
        assert!(!encrypted.contains("Midnight City"));

        let decrypted = decrypt_snapshot(&encrypted, &creds1).unwrap();
        assert!(snap.canonical_eq(&decrypted));

        // Wrong Sync Key must fail authentication tag verification.
        assert!(decrypt_snapshot(&encrypted, &creds2).is_err());

        // Tampered ciphertext must fail authentication tag verification.
        let mut raw = BASE64_STD.decode(&encrypted).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        let tampered = BASE64_STD.encode(raw);
        assert!(decrypt_snapshot(&tampered, &creds1).is_err());
    }

    #[tokio::test]
    async fn cloud_sync_handles_initial_push_pull_and_409_conflict_retry() {
        #[derive(Default)]
        struct MockVault {
            rev: u64,
            blob: Option<String>,
            force_conflict_once: bool,
            conflict_blob: Option<String>,
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let relay_url = format!("http://{addr}");
        let code = generate_sync_code(&relay_url).unwrap();
        let creds = parse_sync_code(&code).unwrap();

        // Prepare a third peer snapshot that will be injected via 409 Conflict during step 3.
        let peer_db = Database::open_in_memory().unwrap();
        let t_peer = sample_track("sp_peer", "Conflict Winner Track");
        peer_db.upsert_track(&t_peer, None).unwrap();
        let peer_pl = peer_db.create_playlist("From Peer Conflict").unwrap();
        peer_db.add_track_to_playlist(&peer_pl.id, &t_peer.uid).unwrap();
        let peer_blob = encrypt_snapshot(&peer_db.export_sync_snapshot().unwrap(), &creds).unwrap();

        let state = Arc::new(Mutex::new(MockVault {
            rev: 0,
            blob: None,
            force_conflict_once: false,
            conflict_blob: Some(peer_blob),
        }));
        let state_srv = Arc::clone(&state);

        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 65536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (head, body) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));

                let (status, resp_body) = {
                    let mut guard = state_srv.lock().unwrap();
                    if first_line.starts_with("GET ") {
                        if let Some(blob) = &guard.blob {
                            (
                                "200 OK",
                                serde_json::json!({
                                    "rev": guard.rev,
                                    "updatedAt": 12345,
                                    "blob": blob
                                })
                                .to_string(),
                            )
                        } else {
                            ("404 Not Found", r#"{"error":"not_found"}"#.to_string())
                        }
                    } else if first_line.starts_with("PUT ") {
                        let if_match: u64 = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("if-match")
                                    .then(|| v.trim().parse::<u64>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
                        let incoming_blob = parsed["blob"].as_str().unwrap().to_string();

                        if guard.force_conflict_once {
                            guard.force_conflict_once = false;
                            guard.rev += 1;
                            guard.blob = guard.conflict_blob.clone();
                            (
                                "409 Conflict",
                                serde_json::json!({
                                    "rev": guard.rev,
                                    "updatedAt": 12346,
                                    "blob": guard.blob.as_deref().unwrap_or("")
                                })
                                .to_string(),
                            )
                        } else if if_match != guard.rev {
                            (
                                "409 Conflict",
                                serde_json::json!({
                                    "rev": guard.rev,
                                    "updatedAt": 12346,
                                    "blob": guard.blob.as_deref().unwrap_or("")
                                })
                                .to_string(),
                            )
                        } else {
                            guard.rev += 1;
                            guard.blob = Some(incoming_blob);
                            (
                                "200 OK",
                                serde_json::json!({
                                    "rev": guard.rev,
                                    "updatedAt": 12347
                                })
                                .to_string(),
                            )
                        }
                    } else {
                        ("400 Bad Request", "{}".to_string())
                    }
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = CloudSyncClient::new();

        // 1. Laptop initial push (GET 404 -> PUT rev 0 -> rev 1).
        let laptop = Database::open_in_memory().unwrap();
        let t1 = sample_track("sp1", "Laptop Track");
        laptop.upsert_track(&t1, None).unwrap();
        let pl1 = laptop.create_playlist("Laptop Mix").unwrap();
        laptop.add_track_to_playlist(&pl1.id, &t1.uid).unwrap();

        let r1 = client.sync_now(&laptop, &creds).await.unwrap();
        assert!(r1.pushed);
        assert_eq!(r1.revision, 1);

        // 2. iPhone pulls Laptop Mix (GET 200 -> merge -> canonical eq -> no PUT needed!).
        let iphone = Database::open_in_memory().unwrap();
        let r2 = client.sync_now(&iphone, &creds).await.unwrap();
        assert!(r2.pulled);
        assert!(!r2.pushed);
        assert_eq!(r2.playlists_added, 1);
        assert_eq!(iphone.get_playlist_tracks(&pl1.id).unwrap().len(), 1);

        // 3. iPhone adds a track and hits a 409 Conflict on PUT -> auto-merges peer conflict & retries PUT!
        let t2 = sample_track("sp2", "iPhone Track");
        iphone.upsert_track(&t2, None).unwrap();
        iphone.add_track_to_playlist(&pl1.id, &t2.uid).unwrap();
        state.lock().unwrap().force_conflict_once = true;

        let r3 = client.sync_now(&iphone, &creds).await.unwrap();
        assert!(r3.pushed);
        assert_eq!(r3.revision, 3);
        let iphone_playlists = iphone.list_playlists().unwrap();
        assert_eq!(
            iphone_playlists.len(),
            2,
            "must preserve both Laptop Mix and peer conflict playlist after 409 merge-retry"
        );

        server.abort();
    }

    #[tokio::test]
    async fn pull_replace_and_force_push_modes_work_and_guard_empty_vault() {
        #[derive(Default)]
        struct VaultState {
            rev: u64,
            blob: Option<String>,
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let code = generate_sync_code(&format!("http://{addr}")).unwrap();
        let creds = parse_sync_code(&code).unwrap();

        let state = Arc::new(Mutex::new(VaultState::default()));
        let state_srv = Arc::clone(&state);

        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 65536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (_head, body) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));

                let (status, resp_body) = {
                    let mut guard = state_srv.lock().unwrap();
                    if first_line.starts_with("GET ") {
                        if let Some(blob) = &guard.blob {
                            (
                                "200 OK",
                                serde_json::json!({ "rev": guard.rev, "blob": blob }).to_string(),
                            )
                        } else {
                            ("404 Not Found", r#"{"error":"not_found"}"#.to_string())
                        }
                    } else if first_line.starts_with("PUT ") {
                        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
                        guard.rev += 1;
                        guard.blob = Some(parsed["blob"].as_str().unwrap().to_string());
                        (
                            "200 OK",
                            serde_json::json!({ "rev": guard.rev }).to_string(),
                        )
                    } else {
                        ("400 Bad Request", "{}".to_string())
                    }
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = CloudSyncClient::new();
        let pc = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = sample_track("sp1", "PC Track");
        let t2 = sample_track("sp2", "Old iPhone Track");
        pc.upsert_track(&t1, None).unwrap();
        let pc_pl = pc.create_playlist("PC Only").unwrap();
        pc.add_track_to_playlist(&pc_pl.id, &t1.uid).unwrap();

        iphone.upsert_track(&t2, None).unwrap();
        let ios_pl = iphone.create_playlist("Old iPhone").unwrap();
        iphone.add_track_to_playlist(&ios_pl.id, &t2.uid).unwrap();

        // 1. PullReplace on empty 404 vault MUST fail safely without wiping iPhone playlists!
        assert!(client
            .sync_with_mode(&iphone, &creds, CloudSyncMode::PullReplace)
            .await
            .is_err());
        assert_eq!(iphone.list_playlists().unwrap().len(), 1);

        // 2. PC pushes its playlist via ForcePush -> rev 1.
        let r_push = client
            .sync_with_mode(&pc, &creds, CloudSyncMode::ForcePush)
            .await
            .unwrap();
        assert!(r_push.pushed);
        assert!(!r_push.pulled);
        assert_eq!(r_push.revision, 1);

        // 3. iPhone runs PullReplace -> matches PC 1:1 without pushing Old iPhone up!
        let r_pull = client
            .sync_with_mode(&iphone, &creds, CloudSyncMode::PullReplace)
            .await
            .unwrap();
        assert!(r_pull.pulled);
        assert!(!r_pull.pushed);
        assert_eq!(r_pull.playlists_added, 1);
        assert_eq!(r_pull.playlists_deleted, 1);
        let ios_lists = iphone.list_playlists().unwrap();
        assert_eq!(ios_lists.len(), 1);
        assert_eq!(ios_lists[0].id, pc_pl.id);

        server.abort();
    }

    #[test]
    fn v2_gzip_envelope_shrinks_snapshot_and_decrypts_legacy_v1() {
        let code = generate_sync_code("https://sync.example.com").unwrap();
        let creds = parse_sync_code(&code).unwrap();

        let db = Database::open_in_memory().unwrap();
        let pl = db.create_playlist("Big Mix").unwrap();
        for i in 0..40 {
            let t = sample_track(&format!("sp_track_{i:04}"), &format!("Long Track Title {i}"));
            db.upsert_track(&t, None).unwrap();
            db.add_track_to_playlist(&pl.id, &t.uid).unwrap();
        }
        let snapshot = db.export_sync_snapshot().unwrap();
        let raw_json_len = serde_json::to_vec(&snapshot).unwrap().len();

        let v2_blob = encrypt_snapshot(&snapshot, &creds).unwrap();
        let v2_raw = BASE64_STD.decode(&v2_blob).unwrap();
        assert_eq!(v2_raw[0], ENVELOPE_VERSION_V2_GZIP);
        // Gzipped ciphertext should be dramatically smaller than raw JSON.
        assert!(v2_raw.len() * 2 < raw_json_len);
        let roundtrip_v2 = decrypt_snapshot(&v2_blob, &creds).unwrap();
        assert!(roundtrip_v2.canonical_eq(&snapshot));

        // Build a legacy v1 uncompressed envelope manually and verify backward-compatible decode.
        let plaintext = serde_json::to_vec(&snapshot).unwrap();
        let cipher = Aes256Gcm::new_from_slice(&creds.enc_key).unwrap();
        let nonce_bytes = [7u8; NONCE_LEN];
        let ct = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &plaintext,
                    aad: creds.vault_id.as_bytes(),
                },
            )
            .unwrap();
        let mut v1_env = vec![ENVELOPE_VERSION_V1];
        v1_env.extend_from_slice(&nonce_bytes);
        v1_env.extend_from_slice(&ct);
        let v1_blob = BASE64_STD.encode(v1_env);
        let roundtrip_v1 = decrypt_snapshot(&v1_blob, &creds).unwrap();
        assert!(roundtrip_v1.canonical_eq(&snapshot));
    }

    #[tokio::test]
    async fn merge_sync_uses_if_none_match_and_short_circuits_on_304() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let code = generate_sync_code(&format!("http://{addr}")).unwrap();
        let creds = parse_sync_code(&code).unwrap();

        let saw_if_none_match = Arc::new(Mutex::new(false));
        let flag_clone = Arc::clone(&saw_if_none_match);
        let server = tokio::spawn(async move {
            let mut blob_store: Option<String> = None;
            let mut rev: u64 = 0;
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 65_536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let resp = if first_line.starts_with("GET ") {
                    let has_inm = req.lines().any(|l| {
                        l.to_ascii_lowercase().starts_with("if-none-match:")
                            && l.contains(&rev.to_string())
                    });
                    if rev > 0 && has_inm {
                        *flag_clone.lock().unwrap() = true;
                        format!(
                            "HTTP/1.1 304 Not Modified\r\nETag: \"{rev}\"\r\nConnection: close\r\n\r\n"
                        )
                    } else if let Some(ref b) = blob_store {
                        let body = serde_json::json!({ "rev": rev, "blob": b }).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"{rev}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                            .to_string()
                    }
                } else if first_line.starts_with("PUT ") {
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                    let parsed: serde_json::Value = serde_json::from_str(body_str).unwrap();
                    blob_store = Some(parsed["blob"].as_str().unwrap().to_string());
                    rev += 1;
                    let body = serde_json::json!({ "rev": rev }).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"{rev}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = CloudSyncClient::new();
        let db = Database::open_in_memory().unwrap();
        let t = sample_track("sp304", "Cached Sync Song");
        db.upsert_track(&t, None).unwrap();
        let pl = db.create_playlist("Sync 304 Test").unwrap();
        db.add_track_to_playlist(&pl.id, &t.uid).unwrap();

        // First sync pushes rev 1 and clears local_dirty.
        let r1 = client.sync_now(&db, &creds).await.unwrap();
        assert!(r1.pushed);
        assert_eq!(r1.revision, 1);

        // Second sync with no local edits sends If-None-Match: "1" and gets 304 (0 bytes downloaded!).
        let r2 = client.sync_now(&db, &creds).await.unwrap();
        assert!(!r2.pulled);
        assert!(!r2.pushed);
        assert!(!r2.local_changed);
        assert_eq!(r2.revision, 1);
        assert!(*saw_if_none_match.lock().unwrap());

        server.abort();
    }
}
