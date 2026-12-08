use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use base64::Engine;
use lume_core::CoreError;
use lume_storage::{Database, MergeSummary, SyncSnapshot};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// URI/code prefix embedded into QR codes and copyable sync codes.
pub const SYNC_CODE_PREFIX: &str = "lume-sync-v1:";

const ENVELOPE_VERSION_V1: u8 = 1;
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
pub fn encrypt_snapshot(
    snapshot: &SyncSnapshot,
    creds: &SyncCredentials,
) -> Result<String, CoreError> {
    let plaintext = serde_json::to_vec(snapshot)
        .map_err(|e| CoreError::Storage(format!("Sync snapshot serialize error: {e}")))?;

    let cipher = Aes256Gcm::new_from_slice(&creds.enc_key)
        .map_err(|_| CoreError::InvalidInput("Failed to initialize AES-256-GCM cipher".into()))?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &plaintext,
                aad: creds.vault_id.as_bytes(),
            },
        )
        .map_err(|_| CoreError::Storage("Failed to encrypt sync snapshot".into()))?;

    let mut envelope = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    envelope.push(ENVELOPE_VERSION_V1);
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&ciphertext);
    Ok(BASE64_STD.encode(envelope))
}

/// Decrypts and authenticates an AES-256-GCM vault blob back into a `SyncSnapshot`.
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
    if envelope[0] != ENVELOPE_VERSION_V1 {
        return Err(CoreError::InvalidInput(format!(
            "Unsupported sync envelope version: {}",
            envelope[0]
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

    serde_json::from_slice(&plaintext)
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

impl CloudSyncClient {
    pub fn new() -> Self {
        let http = Client::builder()
            .user_agent("LumeMusic-Sync/1.0")
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { http }
    }

    /// `Send`-safe wrapper around `sync_now` for multi-threaded async runtimes (`iced`, `lume-ffi`):
    /// opens the WAL SQLite database per step inside `spawn_blocking` so `!Sync` `rusqlite::Connection`
    /// is never held across an `.await` point.
    pub async fn sync_now_path(
        &self,
        db_path: &std::path::Path,
        creds: &SyncCredentials,
    ) -> Result<CloudSyncReport, CoreError> {
        let vault_url = format!("{}/v1/vault/{}", creds.relay_url, creds.vault_id);
        let auth_header = format!("Bearer {}", creds.auth_token);

        let get_resp = self
            .http
            .get(&vault_url)
            .header("Authorization", &auth_header)
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("Cloud sync GET failed: {e}")))?;

        let mut expected_rev: u64;
        let mut pulled = false;
        let mut total_merge = MergeSummary::default();
        let needs_push: bool;

        match get_resp.status() {
            StatusCode::NOT_FOUND => {
                expected_rev = 0;
                needs_push = true;
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(CoreError::InvalidInput(
                    "Sync relay rejected authorization token — check your Sync Code.".into(),
                ));
            }
            status if !status.is_success() => {
                let body = get_resp.text().await.unwrap_or_default();
                return Err(CoreError::Network(format!(
                    "Cloud sync GET returned {status}: {body}"
                )));
            }
            _ => {
                let payload: VaultGetResponse = get_resp
                    .json()
                    .await
                    .map_err(|e| CoreError::Network(format!("Invalid vault GET JSON: {e}")))?;
                expected_rev = payload.rev;
                if !payload.blob.trim().is_empty() {
                    let remote_snapshot = decrypt_snapshot(&payload.blob, creds)?;
                    let path_buf = db_path.to_path_buf();
                    let merged = tokio::task::spawn_blocking(move || -> Result<MergeSummary, CoreError> {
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

                let put_resp = self
                    .http
                    .put(&vault_url)
                    .header("Authorization", &auth_header)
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
                        final_rev = res.rev;
                        pushed = true;
                        break;
                    }
                    StatusCode::CONFLICT => {
                        let conflict: VaultGetResponse = put_resp.json().await.map_err(|e| {
                            CoreError::Network(format!("Invalid 409 conflict JSON: {e}"))
                        })?;
                        expected_rev = conflict.rev;
                        if !conflict.blob.trim().is_empty() {
                            let latest_remote = decrypt_snapshot(&conflict.blob, creds)?;
                            let path_buf = db_path.to_path_buf();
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
                        if attempt + 1 == MAX_CONFLICT_RETRIES {
                            return Err(CoreError::Network(
                                "Cloud sync conflict persisted after retries; try syncing again."
                                    .into(),
                            ));
                        }
                    }
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        return Err(CoreError::InvalidInput(
                            "Sync relay rejected write token — check your Sync Code.".into(),
                        ));
                    }
                    StatusCode::PAYLOAD_TOO_LARGE => {
                        return Err(CoreError::InvalidInput(
                            "Playlist sync snapshot exceeds relay size limit (1.5 MiB).".into(),
                        ));
                    }
                    status => {
                        let body = put_resp.text().await.unwrap_or_default();
                        return Err(CoreError::Network(format!(
                            "Cloud sync PUT returned {status}: {body}"
                        )));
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

    /// Executes a complete bidirectional E2EE playlist sync against the relay:
    /// 1. `GET` latest encrypted vault (if any), decrypt, and merge into local SQLite.
    /// 2. If remote didn't exist or merged local state differs from remote, encrypt & `PUT`
    ///    with `If-Match: <rev>`, automatically re-merging and retrying up to 3× on `409 Conflict`.
    pub async fn sync_now(
        &self,
        db: &Database,
        creds: &SyncCredentials,
    ) -> Result<CloudSyncReport, CoreError> {
        let vault_url = format!("{}/v1/vault/{}", creds.relay_url, creds.vault_id);
        let auth_header = format!("Bearer {}", creds.auth_token);

        let get_resp = self
            .http
            .get(&vault_url)
            .header("Authorization", &auth_header)
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("Cloud sync GET failed: {e}")))?;

        let mut expected_rev: u64;
        let mut pulled = false;
        let mut total_merge = MergeSummary::default();
        let needs_push: bool;

        match get_resp.status() {
            StatusCode::NOT_FOUND => {
                // Brand new vault on server: push local playlists if any exist (or even empty baseline).
                expected_rev = 0;
                needs_push = true;
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(CoreError::InvalidInput(
                    "Sync relay rejected authorization token — check your Sync Code.".into(),
                ));
            }
            status if !status.is_success() => {
                let body = get_resp.text().await.unwrap_or_default();
                return Err(CoreError::Network(format!(
                    "Cloud sync GET returned {status}: {body}"
                )));
            }
            _ => {
                let payload: VaultGetResponse = get_resp
                    .json()
                    .await
                    .map_err(|e| CoreError::Network(format!("Invalid vault GET JSON: {e}")))?;
                expected_rev = payload.rev;
                if !payload.blob.trim().is_empty() {
                    let remote_snapshot = decrypt_snapshot(&payload.blob, creds)?;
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

                let put_resp = self
                    .http
                    .put(&vault_url)
                    .header("Authorization", &auth_header)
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
                        final_rev = res.rev;
                        pushed = true;
                        break;
                    }
                    StatusCode::CONFLICT => {
                        let conflict: VaultGetResponse = put_resp.json().await.map_err(|e| {
                            CoreError::Network(format!("Invalid 409 conflict JSON: {e}"))
                        })?;
                        expected_rev = conflict.rev;
                        if !conflict.blob.trim().is_empty() {
                            let latest_remote = decrypt_snapshot(&conflict.blob, creds)?;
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
                        if attempt + 1 == MAX_CONFLICT_RETRIES {
                            return Err(CoreError::Network(
                                "Cloud sync conflict persisted after retries; try syncing again."
                                    .into(),
                            ));
                        }
                    }
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        return Err(CoreError::InvalidInput(
                            "Sync relay rejected write token — check your Sync Code.".into(),
                        ));
                    }
                    StatusCode::PAYLOAD_TOO_LARGE => {
                        return Err(CoreError::InvalidInput(
                            "Playlist sync snapshot exceeds relay size limit (1.5 MiB).".into(),
                        ));
                    }
                    status => {
                        let body = put_resp.text().await.unwrap_or_default();
                        return Err(CoreError::Network(format!(
                            "Cloud sync PUT returned {status}: {body}"
                        )));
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
}
