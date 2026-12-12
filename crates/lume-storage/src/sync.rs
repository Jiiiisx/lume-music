use std::collections::{BTreeMap, HashMap, HashSet};

use lume_core::{Track, TrackSource};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::{
    normalize_epoch_ms, now_epoch_ms, playlist_track_tombstone_key, row_to_track, source_parts,
    Database,
};
use crate::error::StorageError;

/// Current serialized wire schema version for encrypted playlist sync snapshots.
pub const SYNC_SNAPSHOT_VERSION: u32 = 1;

/// Retention window for tombstones (90 days in milliseconds).
pub const TOMBSTONE_RETENTION_MS: i64 = 90 * 24 * 60 * 60 * 1_000;

/// Single track entry inside a synced playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPlaylistItem {
    pub track_uid: String,
    pub added_at_ms: i64,
}

/// Synced playlist record (metadata + ordered non-local track items).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPlaylistRecord {
    pub id: String,
    pub name: String,
    pub origin: String,
    pub source_url: Option<String>,
    pub is_editable: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub tracks_updated_at_ms: i64,
    pub items: Vec<SyncPlaylistItem>,
}

/// Tombstone preventing deleted playlists or removed tracks from being resurrected by offline peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTombstone {
    pub entity_type: String,
    pub entity_key: String,
    pub deleted_at_ms: i64,
}

/// Complete playlist-sync snapshot serialized to JSON before client-side AES-256-GCM encryption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncSnapshot {
    pub version: u32,
    pub exported_at_ms: i64,
    pub playlists: Vec<SyncPlaylistRecord>,
    pub tracks: Vec<Track>,
    pub tombstones: Vec<SyncTombstone>,
}

impl SyncSnapshot {
    /// Returns true when two snapshots carry identical synced playlists, streaming tracks, and
    /// tombstones (ignoring `exported_at_ms`). Used to skip no-op cloud writes.
    pub fn canonical_eq(&self, other: &Self) -> bool {
        self.version == other.version
            && self.playlists == other.playlists
            && self.tracks == other.tracks
            && self.tombstones == other.tombstones
    }
}

/// Local SQLite sync checkpoint (`sync_state` table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SyncStateRecord {
    pub last_revision: u64,
    pub last_synced_at_ms: i64,
    pub local_dirty: bool,
}

/// Summary of merging a remote `SyncSnapshot` into the local SQLite database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MergeSummary {
    pub playlists_added: usize,
    pub playlists_updated: usize,
    pub playlists_deleted: usize,
    pub tracks_upserted: usize,
    pub local_changed: bool,
    pub remote_needs_push: bool,
}

fn is_syncable_source(source: &TrackSource) -> bool {
    !matches!(source, TrackSource::Local { .. })
}

fn is_syncable_source_type(source_type: &str) -> bool {
    matches!(source_type, "spotify" | "ytm")
}

/// Normalizes an imported playlist URL (strips query parameters like `?si=...`, fragments, and
/// trailing slashes) so independently imported playlists on PC & iPhone match reliably.
fn normalize_source_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let clean = without_query.trim_end_matches('/').to_ascii_lowercase();
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Normalizes a playlist display name for safe 1-to-1 deduplication across devices.
fn normalize_playlist_name(raw: &str) -> Option<String> {
    let collapsed: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

fn is_playlist_alive(
    pl: &SyncPlaylistRecord,
    tombstones: &HashMap<(String, String), i64>,
) -> bool {
    let deleted_at = tombstones
        .get(&("playlist".to_string(), pl.id.clone()))
        .copied()
        .unwrap_or(0);
    let latest = pl.updated_at_ms.max(pl.tracks_updated_at_ms);
    !(deleted_at > 0 && deleted_at >= latest)
}

/// Finds deterministic 1-to-1 duplicate pairs `(local_id -> remote_id)` for playlists created or
/// imported independently on two devices before Cloud Sync was linked:
/// - Pass 1: matching normalized `source_url` (e.g. same Spotify/YTM playlist URL).
/// - Pass 2: unique matching normalized `name` (case/whitespace-insensitive).
fn match_duplicate_playlists(
    local_playlists: &[SyncPlaylistRecord],
    remote_playlists: &[SyncPlaylistRecord],
    tombstones: &HashMap<(String, String), i64>,
) -> HashMap<String, String> {
    let local_ids: HashSet<&str> = local_playlists.iter().map(|p| p.id.as_str()).collect();
    let remote_ids: HashSet<&str> = remote_playlists.iter().map(|p| p.id.as_str()).collect();

    let unmatched_local: Vec<&SyncPlaylistRecord> = local_playlists
        .iter()
        .filter(|p| !remote_ids.contains(p.id.as_str()) && is_playlist_alive(p, tombstones))
        .collect();
    let unmatched_remote: Vec<&SyncPlaylistRecord> = remote_playlists
        .iter()
        .filter(|p| !local_ids.contains(p.id.as_str()) && is_playlist_alive(p, tombstones))
        .collect();

    let mut local_to_remote: HashMap<String, String> = HashMap::new();
    let mut used_remote: HashSet<&str> = HashSet::new();

    // Pass 1: match by unique normalized `source_url`.
    let mut remote_by_url: HashMap<String, Vec<&SyncPlaylistRecord>> = HashMap::new();
    for rp in &unmatched_remote {
        if let Some(url) = rp.source_url.as_deref().and_then(normalize_source_url) {
            remote_by_url.entry(url).or_default().push(rp);
        }
    }
    let mut local_by_url: HashMap<String, Vec<&SyncPlaylistRecord>> = HashMap::new();
    for lp in &unmatched_local {
        if let Some(url) = lp.source_url.as_deref().and_then(normalize_source_url) {
            local_by_url.entry(url).or_default().push(lp);
        }
    }
    for (url, lps) in &local_by_url {
        if lps.len() == 1 {
            if let Some(rps) = remote_by_url.get(url) {
                if rps.len() == 1 {
                    local_to_remote.insert(lps[0].id.clone(), rps[0].id.clone());
                    used_remote.insert(rps[0].id.as_str());
                }
            }
        }
    }

    // Pass 2: match remaining by unique normalized `name`.
    let mut remote_by_name: HashMap<String, Vec<&SyncPlaylistRecord>> = HashMap::new();
    for rp in &unmatched_remote {
        if used_remote.contains(rp.id.as_str()) {
            continue;
        }
        if let Some(name) = normalize_playlist_name(&rp.name) {
            remote_by_name.entry(name).or_default().push(rp);
        }
    }
    let mut local_by_name: HashMap<String, Vec<&SyncPlaylistRecord>> = HashMap::new();
    for lp in &unmatched_local {
        if local_to_remote.contains_key(&lp.id) {
            continue;
        }
        if let Some(name) = normalize_playlist_name(&lp.name) {
            local_by_name.entry(name).or_default().push(lp);
        }
    }
    for (name, lps) in &local_by_name {
        if lps.len() == 1 {
            if let Some(rps) = remote_by_name.get(name) {
                if rps.len() == 1 {
                    local_to_remote.insert(lps[0].id.clone(), rps[0].id.clone());
                    used_remote.insert(rps[0].id.as_str());
                }
            }
        }
    }

    local_to_remote
}

fn upsert_remote_track_tx(
    tx: &rusqlite::Transaction<'_>,
    track: &Track,
    now_ms: i64,
) -> Result<(), StorageError> {
    let (source_type, source_id) = source_parts(&track.source);
    let artists_json = serde_json::to_string(&track.artists)
        .map_err(|e| StorageError::Serialization(e.to_string()))?;
    tx.execute(
        r#"
        INSERT INTO tracks (
            uid, source_type, source_id, title, artists_json, album,
            duration_ms, artwork_ref, is_liked, file_mtime, updated_at
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, NULL, ?9)
        ON CONFLICT(uid) DO UPDATE SET
            title = excluded.title,
            artists_json = excluded.artists_json,
            album = COALESCE(excluded.album, tracks.album),
            duration_ms = CASE
                WHEN excluded.duration_ms > 0 THEN excluded.duration_ms
                ELSE tracks.duration_ms
            END,
            artwork_ref = COALESCE(tracks.artwork_ref, excluded.artwork_ref)
        "#,
        params![
            track.uid,
            source_type,
            source_id,
            track.title,
            artists_json,
            track.album,
            track.duration_ms as i64,
            track.artwork_ref,
            now_ms,
        ],
    )?;
    Ok(())
}

/// Snapshots any Desktop `TrackSource::Local` items inside existing local playlists so they are
/// never erased when rewriting `playlist_tracks`.
fn snapshot_local_file_items(
    conn: &rusqlite::Connection,
) -> Result<HashMap<String, Vec<(String, i64)>>, StorageError> {
    let mut preserved: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    let mut stmt = conn.prepare(
        r#"
        SELECT pt.playlist_id, pt.track_uid, pt.added_at
        FROM playlist_tracks pt
        INNER JOIN tracks t ON t.uid = pt.track_uid
        WHERE t.source_type = 'local'
        ORDER BY pt.playlist_id ASC, pt.position ASC
        "#,
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (pl_id, uid, added_at) = row?;
        preserved.entry(pl_id).or_default().push((uid, added_at));
    }
    Ok(preserved)
}

/// Merge two ordered track lists for the same playlist without dropping concurrent additions
/// or resurrecting tombstoned removals.
fn merge_playlist_items(
    playlist_id: &str,
    local_items: &[SyncPlaylistItem],
    local_tracks_updated_at: i64,
    remote_items: &[SyncPlaylistItem],
    remote_tracks_updated_at: i64,
    merged_tombstones: &HashMap<(String, String), i64>,
) -> Vec<SyncPlaylistItem> {
    let (primary, secondary) = if remote_tracks_updated_at > local_tracks_updated_at {
        (remote_items, local_items)
    } else {
        (local_items, remote_items)
    };

    let is_killed_by_tombstone = |item: &SyncPlaylistItem| -> bool {
        let tb_key = playlist_track_tombstone_key(playlist_id, &item.track_uid);
        merged_tombstones
            .get(&("playlist_track".to_string(), tb_key))
            .is_some_and(|&del_at| del_at >= item.added_at_ms)
    };

    let mut result: Vec<SyncPlaylistItem> = Vec::with_capacity(primary.len() + secondary.len());
    let mut seen_uids: HashSet<String> = HashSet::new();

    for item in primary {
        if is_killed_by_tombstone(item) {
            continue;
        }
        seen_uids.insert(item.track_uid.clone());
        result.push(item.clone());
    }

    // Preserve tracks added concurrently on the other device that aren't already in `primary`
    // and haven't been explicitly removed by a newer tombstone.
    for item in secondary {
        if is_killed_by_tombstone(item) {
            continue;
        }
        if !seen_uids.contains(&item.track_uid) {
            seen_uids.insert(item.track_uid.clone());
            result.push(item.clone());
        }
    }

    result
}

impl Database {
    pub fn get_sync_state(&self) -> Result<SyncStateRecord, StorageError> {
        let row = self
            .connection()
            .query_row(
                "SELECT last_revision, last_synced_at, local_dirty FROM sync_state WHERE id = 1",
                [],
                |r| {
                    let rev: i64 = r.get(0)?;
                    let synced_at: i64 = r.get(1)?;
                    let dirty: i64 = r.get(2)?;
                    Ok(SyncStateRecord {
                        last_revision: rev.max(0) as u64,
                        last_synced_at_ms: synced_at,
                        local_dirty: dirty != 0,
                    })
                },
            )
            .optional()?;
        Ok(row.unwrap_or_default())
    }

    pub fn mark_sync_completed(
        &self,
        revision: u64,
        synced_at_ms: i64,
    ) -> Result<(), StorageError> {
        self.connection().execute(
            r#"
            INSERT INTO sync_state (id, last_revision, last_synced_at, local_dirty)
            VALUES (1, ?1, ?2, 0)
            ON CONFLICT(id) DO UPDATE SET
                last_revision = excluded.last_revision,
                last_synced_at = excluded.last_synced_at,
                local_dirty = 0
            "#,
            params![revision as i64, synced_at_ms],
        )?;
        Ok(())
    }

    pub fn reset_sync_state(&self) -> Result<(), StorageError> {
        self.connection().execute(
            "UPDATE sync_state SET last_revision = 0, last_synced_at = 0, local_dirty = 1 WHERE id = 1",
            [],
        )?;
        Ok(())
    }

    /// Exports a canonical `SyncSnapshot` containing all playlists, their streaming (`spotify`/`ytm`)
    /// tracks in order, referenced streaming track metadata, and recent tombstones (< 90 days).
    pub fn export_sync_snapshot(&self) -> Result<SyncSnapshot, StorageError> {
        let now_ms = now_epoch_ms();
        let conn = self.connection();

        let mut pl_stmt = conn.prepare(
            r#"
            SELECT id, name, origin, source_url, is_editable, created_at, updated_at, tracks_updated_at
            FROM playlists
            ORDER BY id ASC
            "#,
        )?;
        type RawPlaylistRow = (String, String, String, Option<String>, bool, i64, i64, i64);
        let raw_playlists: Vec<RawPlaylistRow> = pl_stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, i64>(4)? != 0,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
        drop(pl_stmt);

        let mut items_stmt = conn.prepare(
            r#"
            SELECT pt.track_uid, pt.added_at, t.source_type
            FROM playlist_tracks pt
            INNER JOIN tracks t ON t.uid = pt.track_uid
            WHERE pt.playlist_id = ?1
            ORDER BY pt.position ASC
            "#,
        )?;

        let mut playlists = Vec::with_capacity(raw_playlists.len());
        let mut referenced_uids: HashSet<String> = HashSet::new();

        for (id, name, origin, source_url, is_editable, created_at, updated_at, tracks_updated_at) in
            raw_playlists
        {
            let created_ms = normalize_epoch_ms(created_at);
            let updated_ms = normalize_epoch_ms(updated_at).max(created_ms);
            let tracks_updated_ms = normalize_epoch_ms(tracks_updated_at).max(updated_ms);

            let items: Vec<SyncPlaylistItem> = items_stmt
                .query_map([&id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|(_, _, source_type)| is_syncable_source_type(source_type))
                .map(|(uid, added_at, _)| {
                    referenced_uids.insert(uid.clone());
                    SyncPlaylistItem {
                        track_uid: uid,
                        added_at_ms: normalize_epoch_ms(added_at),
                    }
                })
                .collect();

            playlists.push(SyncPlaylistRecord {
                id,
                name,
                origin,
                source_url,
                is_editable,
                created_at_ms: created_ms,
                updated_at_ms: updated_ms,
                tracks_updated_at_ms: tracks_updated_ms,
                items,
            });
        }
        drop(items_stmt);

        // Export referenced streaming tracks sorted deterministically by uid.
        let mut sorted_uids: Vec<String> = referenced_uids.into_iter().collect();
        sorted_uids.sort();

        let mut tracks = Vec::with_capacity(sorted_uids.len());
        let mut track_stmt = conn.prepare(
            r#"
            SELECT uid, source_type, source_id, title, artists_json, album,
                   duration_ms, artwork_ref, is_liked
            FROM tracks
            WHERE uid = ?1
            "#,
        )?;
        for uid in &sorted_uids {
            if let Some(mut tr) = track_stmt.query_row([uid], row_to_track).optional()? {
                if is_syncable_source(&tr.source) {
                    // Stage 1 syncs playlists only; keep `is_liked` out of canonical diff noise.
                    tr.is_liked = false;
                    tracks.push(tr);
                }
            }
        }
        drop(track_stmt);

        let min_tb_ts = now_ms.saturating_sub(TOMBSTONE_RETENTION_MS);
        let mut tb_stmt = conn.prepare(
            r#"
            SELECT entity_type, entity_key, deleted_at
            FROM sync_tombstones
            WHERE deleted_at >= ?1
            ORDER BY entity_type ASC, entity_key ASC
            "#,
        )?;
        let tombstones: Vec<SyncTombstone> = tb_stmt
            .query_map([min_tb_ts], |r| {
                Ok(SyncTombstone {
                    entity_type: r.get(0)?,
                    entity_key: r.get(1)?,
                    deleted_at_ms: normalize_epoch_ms(r.get(2)?),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(SyncSnapshot {
            version: SYNC_SNAPSHOT_VERSION,
            exported_at_ms: now_ms,
            playlists,
            tracks,
            tombstones,
        })
    }

    /// Deterministically merges a remote `SyncSnapshot` into the local SQLite database.
    ///
    /// Guarantees:
    /// - Smart Auto-Dedup: reconciles playlists created/imported independently on two devices
    ///   (matching by normalized `source_url` or unique normalized `name`) under the canonical
    ///   remote playlist ID instead of duplicating them.
    /// - Preserves any `TrackSource::Local` tracks already present inside Desktop playlists.
    /// - Honors playlist and track tombstones without resurrecting deleted entries.
    /// - Preserves concurrent track additions made offline on both devices.
    pub fn merge_sync_snapshot(&self, remote: &SyncSnapshot) -> Result<MergeSummary, StorageError> {
        let local = self.export_sync_snapshot()?;
        let now_ms = now_epoch_ms();

        // 1. Merge tombstones (max deleted_at per (entity_type, entity_key)).
        let mut merged_tombstones: HashMap<(String, String), i64> = HashMap::new();
        for tb in local.tombstones.iter().chain(remote.tombstones.iter()) {
            let key = (tb.entity_type.clone(), tb.entity_key.clone());
            let ts = normalize_epoch_ms(tb.deleted_at_ms);
            merged_tombstones
                .entry(key)
                .and_modify(|cur| *cur = (*cur).max(ts))
                .or_insert(ts);
        }

        // 2. Build lookup maps for local & remote playlists and tracks, plus Smart Auto-Dedup map.
        let local_pl_map: HashMap<&str, &SyncPlaylistRecord> = local
            .playlists
            .iter()
            .map(|p| (p.id.as_str(), p))
            .collect();
        let remote_pl_map: HashMap<&str, &SyncPlaylistRecord> = remote
            .playlists
            .iter()
            .map(|p| (p.id.as_str(), p))
            .collect();
        let remote_track_map: HashMap<&str, &Track> = remote
            .tracks
            .iter()
            .filter(|t| is_syncable_source(&t.source))
            .map(|t| (t.uid.as_str(), t))
            .collect();

        // Reconcile independently created/imported local playlists onto their canonical remote ID.
        let dedup_local_to_remote =
            match_duplicate_playlists(&local.playlists, &remote.playlists, &merged_tombstones);
        let mut dedup_remote_from_local: HashMap<&str, &SyncPlaylistRecord> = HashMap::new();
        for (local_id, remote_id) in &dedup_local_to_remote {
            if let Some(lp) = local_pl_map.get(local_id.as_str()).copied() {
                dedup_remote_from_local.insert(remote_id.as_str(), lp);
            }
        }

        let mut all_playlist_ids: Vec<String> = local_pl_map
            .keys()
            .chain(remote_pl_map.keys())
            .map(|s| (*s).to_string())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        all_playlist_ids.sort();

        // Snapshot any Desktop `TrackSource::Local` items inside each existing local playlist so
        // they are never erased when rewriting `playlist_tracks` (and follow remapped IDs).
        let mut preserved_local_items = snapshot_local_file_items(self.connection())?;
        for (old_local_id, new_remote_id) in &dedup_local_to_remote {
            if let Some(items) = preserved_local_items.remove(old_local_id) {
                preserved_local_items
                    .entry(new_remote_id.clone())
                    .or_default()
                    .extend(items);
            }
        }

        let mut summary = MergeSummary::default();
        let mut final_playlists: BTreeMap<String, SyncPlaylistRecord> = BTreeMap::new();
        let mut playlists_to_delete: Vec<String> = Vec::new();
        let mut tracks_needed_from_remote: HashSet<String> = HashSet::new();

        for pl_id in &all_playlist_ids {
            // If this local playlist was deduplicated into a canonical remote playlist ID, drop
            // the redundant local ID and tombstone it so it never resurrects on other devices.
            if let Some(target_remote_id) = dedup_local_to_remote.get(pl_id) {
                let _ = target_remote_id;
                playlists_to_delete.push(pl_id.clone());
                let lp_latest = local_pl_map
                    .get(pl_id.as_str())
                    .map(|p| p.updated_at_ms.max(p.tracks_updated_at_ms))
                    .unwrap_or(0);
                let tb_ts = now_ms.max(lp_latest.saturating_add(1));
                merged_tombstones
                    .entry(("playlist".to_string(), pl_id.clone()))
                    .and_modify(|cur| *cur = (*cur).max(tb_ts))
                    .or_insert(tb_ts);
                summary.playlists_deleted += 1;
                summary.local_changed = true;
                continue;
            }

            let local_pl = local_pl_map
                .get(pl_id.as_str())
                .copied()
                .or_else(|| dedup_remote_from_local.get(pl_id.as_str()).copied());
            let remote_pl = remote_pl_map.get(pl_id.as_str()).copied();
            let pl_deleted_at = merged_tombstones
                .get(&("playlist".to_string(), pl_id.clone()))
                .copied()
                .unwrap_or(0);

            match (local_pl, remote_pl) {
                (Some(lp), Some(rp)) => {
                    let is_dedup_remap = lp.id != *pl_id;
                    let latest_edit = lp
                        .updated_at_ms
                        .max(lp.tracks_updated_at_ms)
                        .max(rp.updated_at_ms)
                        .max(rp.tracks_updated_at_ms);
                    if !is_dedup_remap && pl_deleted_at >= latest_edit && pl_deleted_at > 0 {
                        playlists_to_delete.push(pl_id.clone());
                        summary.playlists_deleted += 1;
                        summary.local_changed = true;
                        continue;
                    }

                    let (name, origin, source_url, is_editable) =
                        if rp.updated_at_ms >= lp.updated_at_ms {
                            (
                                rp.name.clone(),
                                rp.origin.clone(),
                                rp.source_url.clone().or_else(|| lp.source_url.clone()),
                                rp.is_editable,
                            )
                        } else {
                            (
                                lp.name.clone(),
                                lp.origin.clone(),
                                lp.source_url.clone().or_else(|| rp.source_url.clone()),
                                lp.is_editable,
                            )
                        };

                    let merged_items = merge_playlist_items(
                        pl_id,
                        &lp.items,
                        lp.tracks_updated_at_ms,
                        &rp.items,
                        rp.tracks_updated_at_ms,
                        &merged_tombstones,
                    );

                    for item in &merged_items {
                        if remote_track_map.contains_key(item.track_uid.as_str()) {
                            tracks_needed_from_remote.insert(item.track_uid.clone());
                        }
                    }

                    let merged = SyncPlaylistRecord {
                        id: pl_id.clone(),
                        name,
                        origin,
                        source_url,
                        is_editable,
                        created_at_ms: lp.created_at_ms.min(rp.created_at_ms),
                        updated_at_ms: lp.updated_at_ms.max(rp.updated_at_ms),
                        tracks_updated_at_ms: lp.tracks_updated_at_ms.max(rp.tracks_updated_at_ms),
                        items: merged_items,
                    };

                    if is_dedup_remap || &merged != lp {
                        summary.playlists_updated += 1;
                        summary.local_changed = true;
                    }
                    final_playlists.insert(pl_id.clone(), merged);
                }
                (None, Some(rp)) => {
                    let rp_latest = rp.updated_at_ms.max(rp.tracks_updated_at_ms);
                    if pl_deleted_at >= rp_latest && pl_deleted_at > 0 {
                        continue;
                    }
                    let items: Vec<SyncPlaylistItem> = rp
                        .items
                        .iter()
                        .filter(|item| {
                            let tb_key = playlist_track_tombstone_key(pl_id, &item.track_uid);
                            !merged_tombstones
                                .get(&("playlist_track".to_string(), tb_key))
                                .is_some_and(|&del| del >= item.added_at_ms)
                        })
                        .cloned()
                        .collect();
                    for item in &items {
                        if remote_track_map.contains_key(item.track_uid.as_str()) {
                            tracks_needed_from_remote.insert(item.track_uid.clone());
                        }
                    }
                    let mut created = rp.clone();
                    created.items = items;
                    final_playlists.insert(pl_id.clone(), created);
                    summary.playlists_added += 1;
                    summary.local_changed = true;
                }
                (Some(lp), None) => {
                    let lp_latest = lp.updated_at_ms.max(lp.tracks_updated_at_ms);
                    if pl_deleted_at >= lp_latest && pl_deleted_at > 0 {
                        playlists_to_delete.push(pl_id.clone());
                        summary.playlists_deleted += 1;
                        summary.local_changed = true;
                        continue;
                    }
                    final_playlists.insert(pl_id.clone(), lp.clone());
                }
                (None, None) => {}
            }
        }

        // 3. Apply merged state atomically inside one SQLite transaction.
        let tx = self.connection().unchecked_transaction()?;

        // Upsert needed remote streaming tracks (without clobbering existing local likes or higher-res art).
        for uid in &tracks_needed_from_remote {
            if let Some(track) = remote_track_map.get(uid.as_str()) {
                upsert_remote_track_tx(&tx, track, now_ms)?;
                summary.tracks_upserted += 1;
            }
        }

        // Delete playlists killed by tombstones or merged via Smart Auto-Dedup.
        for del_id in &playlists_to_delete {
            tx.execute("DELETE FROM playlists WHERE id = ?1", [del_id])?;
        }

        // Upsert merged playlists & rewrite their track lists (preserving any local-file items).
        for (pl_id, pl) in &final_playlists {
            let changed_from_local = local_pl_map
                .get(pl_id.as_str())
                .map(|lp| *lp != pl)
                .unwrap_or(true);
            if !changed_from_local {
                continue;
            }

            tx.execute(
                r#"
                INSERT INTO playlists (
                    id, name, origin, source_url, is_editable,
                    created_at, updated_at, tracks_updated_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    origin = excluded.origin,
                    source_url = excluded.source_url,
                    is_editable = excluded.is_editable,
                    updated_at = excluded.updated_at,
                    tracks_updated_at = excluded.tracks_updated_at
                "#,
                params![
                    pl.id,
                    pl.name,
                    pl.origin,
                    pl.source_url,
                    if pl.is_editable { 1 } else { 0 },
                    pl.created_at_ms,
                    pl.updated_at_ms,
                    pl.tracks_updated_at_ms,
                ],
            )?;

            tx.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [pl_id])?;

            let mut pos: i64 = 0;
            for item in &pl.items {
                let exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM tracks WHERE uid = ?1",
                        [&item.track_uid],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if exists {
                    tx.execute(
                        r#"
                        INSERT INTO playlist_tracks (playlist_id, track_uid, position, added_at)
                        VALUES (?1, ?2, ?3, ?4)
                        "#,
                        params![pl_id, item.track_uid, pos, item.added_at_ms],
                    )?;
                    pos += 1;
                }
            }

            // Re-append any Desktop-only local audio files belonging to this playlist.
            if let Some(local_files) = preserved_local_items.get(pl_id) {
                for (local_uid, added_at) in local_files {
                    tx.execute(
                        r#"
                        INSERT INTO playlist_tracks (playlist_id, track_uid, position, added_at)
                        VALUES (?1, ?2, ?3, ?4)
                        "#,
                        params![pl_id, local_uid, pos, added_at],
                    )?;
                    pos += 1;
                }
            }
        }

        // Persist merged tombstones.
        for ((entity_type, entity_key), deleted_at) in &merged_tombstones {
            Database::record_tombstone_conn(&tx, entity_type, entity_key, *deleted_at)?;
        }

        tx.commit()?;

        // Check whether the merged snapshot differs from `remote` so caller knows whether to PUT.
        let post_merge = self.export_sync_snapshot()?;
        summary.remote_needs_push = !post_merge.canonical_eq(remote);

        Ok(summary)
    }

    /// Replaces the local playlist list atomically with the authoritative `remote` snapshot
    /// ("Follow PC / Cloud").
    ///
    /// Safety guarantees:
    /// - NEVER deletes rows from `tracks` or `offline_tracks`, so downloaded offline audio on
    ///   iPhone remains 100% intact and playable.
    /// - Preserves any Desktop `TrackSource::Local` audio items belonging to matching playlists.
    /// - Sets `summary.remote_needs_push = false` (never pushes local leftovers back to cloud).
    pub fn replace_with_sync_snapshot(
        &self,
        remote: &SyncSnapshot,
    ) -> Result<MergeSummary, StorageError> {
        let local = self.export_sync_snapshot()?;
        let now_ms = now_epoch_ms();

        let mut remote_tombstones: HashMap<(String, String), i64> = HashMap::new();
        for tb in &remote.tombstones {
            let key = (tb.entity_type.clone(), tb.entity_key.clone());
            let ts = normalize_epoch_ms(tb.deleted_at_ms);
            remote_tombstones
                .entry(key)
                .and_modify(|cur| *cur = (*cur).max(ts))
                .or_insert(ts);
        }

        let local_pl_map: HashMap<&str, &SyncPlaylistRecord> = local
            .playlists
            .iter()
            .map(|p| (p.id.as_str(), p))
            .collect();
        let remote_track_map: HashMap<&str, &Track> = remote
            .tracks
            .iter()
            .filter(|t| is_syncable_source(&t.source))
            .map(|t| (t.uid.as_str(), t))
            .collect();

        // Preserve Desktop `TrackSource::Local` items across exact ID or dedup-matched playlists.
        let mut preserved_local_items = snapshot_local_file_items(self.connection())?;
        let dedup_map =
            match_duplicate_playlists(&local.playlists, &remote.playlists, &remote_tombstones);
        for (old_local_id, new_remote_id) in &dedup_map {
            if let Some(items) = preserved_local_items.remove(old_local_id) {
                preserved_local_items
                    .entry(new_remote_id.clone())
                    .or_default()
                    .extend(items);
            }
        }

        let mut alive_remote_playlists: Vec<SyncPlaylistRecord> = Vec::new();
        let mut alive_remote_ids: HashSet<&str> = HashSet::new();
        let mut tracks_needed: HashSet<String> = HashSet::new();
        let mut summary = MergeSummary::default();

        for rp in &remote.playlists {
            if !is_playlist_alive(rp, &remote_tombstones) {
                continue;
            }
            let items: Vec<SyncPlaylistItem> = rp
                .items
                .iter()
                .filter(|item| {
                    let tb_key = playlist_track_tombstone_key(&rp.id, &item.track_uid);
                    !remote_tombstones
                        .get(&("playlist_track".to_string(), tb_key))
                        .is_some_and(|&del| del >= item.added_at_ms)
                })
                .cloned()
                .collect();
            for item in &items {
                if remote_track_map.contains_key(item.track_uid.as_str()) {
                    tracks_needed.insert(item.track_uid.clone());
                }
            }
            let mut clean_pl = rp.clone();
            clean_pl.items = items;
            match local_pl_map.get(clean_pl.id.as_str()) {
                None => {
                    summary.playlists_added += 1;
                    summary.local_changed = true;
                }
                Some(lp) if **lp != clean_pl => {
                    summary.playlists_updated += 1;
                    summary.local_changed = true;
                }
                Some(_) => {}
            }
            alive_remote_ids.insert(rp.id.as_str());
            alive_remote_playlists.push(clean_pl);
        }

        for lp in &local.playlists {
            if !alive_remote_ids.contains(lp.id.as_str()) {
                summary.playlists_deleted += 1;
                summary.local_changed = true;
            }
        }

        let tx = self.connection().unchecked_transaction()?;

        for uid in &tracks_needed {
            if let Some(track) = remote_track_map.get(uid.as_str()) {
                upsert_remote_track_tx(&tx, track, now_ms)?;
                summary.tracks_upserted += 1;
            }
        }

        // Replace playlists & tombstones atomically (`tracks` and `offline_tracks` remain untouched).
        tx.execute("DELETE FROM playlists", [])?;
        tx.execute("DELETE FROM sync_tombstones", [])?;

        for pl in &alive_remote_playlists {
            tx.execute(
                r#"
                INSERT INTO playlists (
                    id, name, origin, source_url, is_editable,
                    created_at, updated_at, tracks_updated_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                "#,
                params![
                    pl.id,
                    pl.name,
                    pl.origin,
                    pl.source_url,
                    if pl.is_editable { 1 } else { 0 },
                    pl.created_at_ms,
                    pl.updated_at_ms,
                    pl.tracks_updated_at_ms,
                ],
            )?;

            let mut pos: i64 = 0;
            for item in &pl.items {
                let exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM tracks WHERE uid = ?1",
                        [&item.track_uid],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if exists {
                    tx.execute(
                        r#"
                        INSERT INTO playlist_tracks (playlist_id, track_uid, position, added_at)
                        VALUES (?1, ?2, ?3, ?4)
                        "#,
                        params![pl.id, item.track_uid, pos, item.added_at_ms],
                    )?;
                    pos += 1;
                }
            }

            if let Some(local_files) = preserved_local_items.get(&pl.id) {
                for (local_uid, added_at) in local_files {
                    tx.execute(
                        r#"
                        INSERT INTO playlist_tracks (playlist_id, track_uid, position, added_at)
                        VALUES (?1, ?2, ?3, ?4)
                        "#,
                        params![pl.id, local_uid, pos, added_at],
                    )?;
                    pos += 1;
                }
            }
        }

        for ((entity_type, entity_key), deleted_at) in &remote_tombstones {
            Database::record_tombstone_conn(&tx, entity_type, entity_key, *deleted_at)?;
        }

        tx.commit()?;
        summary.remote_needs_push = false;
        Ok(summary)
    }

    /// Records tombstones locally for any playlist or playlist-track present in `remote` that is
    /// absent locally, so a subsequent `ForcePush` cleanly removes those obsolete entries on peer
    /// devices during their next normal sync.
    pub fn record_tombstones_for_removed_remote_entries(
        &self,
        remote: &SyncSnapshot,
    ) -> Result<usize, StorageError> {
        let local = self.export_sync_snapshot()?;
        let now_ms = now_epoch_ms();
        let local_map: HashMap<&str, &SyncPlaylistRecord> = local
            .playlists
            .iter()
            .map(|p| (p.id.as_str(), p))
            .collect();

        let mut recorded = 0usize;
        let tx = self.connection().unchecked_transaction()?;

        for rp in &remote.playlists {
            match local_map.get(rp.id.as_str()) {
                None => {
                    let rp_latest = rp.updated_at_ms.max(rp.tracks_updated_at_ms);
                    let ts = now_ms.max(rp_latest.saturating_add(1));
                    Database::record_tombstone_conn(&tx, "playlist", &rp.id, ts)?;
                    recorded += 1;
                }
                Some(lp) => {
                    let local_uids: HashSet<&str> =
                        lp.items.iter().map(|i| i.track_uid.as_str()).collect();
                    for item in &rp.items {
                        if !local_uids.contains(item.track_uid.as_str()) {
                            let tb_key = playlist_track_tombstone_key(&rp.id, &item.track_uid);
                            let ts = now_ms.max(item.added_at_ms.saturating_add(1));
                            Database::record_tombstone_conn(&tx, "playlist_track", &tb_key, ts)?;
                            recorded += 1;
                        }
                    }
                }
            }
        }

        // Bump local playlists' `tracks_updated_at` slightly past remote's timestamps so ordering
        // from this device wins authoritatively on peers.
        for rp in &remote.playlists {
            if let Some(lp) = local_map.get(rp.id.as_str()) {
                let win_ts = now_ms.max(rp.updated_at_ms.max(rp.tracks_updated_at_ms) + 1);
                if lp.tracks_updated_at_ms < win_ts || lp.updated_at_ms < win_ts {
                    tx.execute(
                        "UPDATE playlists SET updated_at = MAX(updated_at, ?1), tracks_updated_at = MAX(tracks_updated_at, ?1) WHERE id = ?2",
                        params![win_ts, lp.id],
                    )?;
                }
            }
        }

        tx.commit()?;
        Ok(recorded)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn mk_spotify_track(id: &str, title: &str) -> Track {
        let source = TrackSource::Spotify { id: id.into() };
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration_ms: 200_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    fn mk_local_track(path: &str, title: &str) -> Track {
        let source = TrackSource::Local {
            path: PathBuf::from(path),
        };
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.into(),
            artists: vec!["Local Artist".into()],
            album: None,
            duration_ms: 180_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    #[test]
    fn merges_concurrent_additions_from_laptop_and_iphone_without_data_loss() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = mk_spotify_track("sp1", "Song One");
        let t2 = mk_spotify_track("sp2", "Song Two");
        let t3 = mk_spotify_track("sp3", "Song Three");

        // Laptop creates playlist with Song One, then syncs to iPhone.
        laptop.upsert_track(&t1, None).unwrap();
        let pl = laptop.create_playlist("Road Trip").unwrap();
        laptop.add_track_to_playlist(&pl.id, &t1.uid).unwrap();

        let snap0 = laptop.export_sync_snapshot().unwrap();
        let init_merge = iphone.merge_sync_snapshot(&snap0).unwrap();
        assert_eq!(init_merge.playlists_added, 1);
        assert_eq!(iphone.get_playlist_tracks(&pl.id).unwrap().len(), 1);

        // Offline concurrent edits: Laptop adds Song Two; iPhone adds Song Three.
        laptop.upsert_track(&t2, None).unwrap();
        laptop.add_track_to_playlist(&pl.id, &t2.uid).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(5));

        iphone.upsert_track(&t3, None).unwrap();
        iphone.add_track_to_playlist(&pl.id, &t3.uid).unwrap();

        // Laptop pulls iPhone snapshot -> must retain Song One, Song Two, AND Song Three!
        let iphone_snap = iphone.export_sync_snapshot().unwrap();
        let summary = laptop.merge_sync_snapshot(&iphone_snap).unwrap();
        assert!(summary.local_changed);
        assert!(summary.remote_needs_push);

        let merged_uids: HashSet<String> = laptop
            .get_playlist_tracks(&pl.id)
            .unwrap()
            .into_iter()
            .map(|t| t.uid)
            .collect();
        assert_eq!(merged_uids.len(), 3);
        assert!(merged_uids.contains(&t1.uid));
        assert!(merged_uids.contains(&t2.uid));
        assert!(merged_uids.contains(&t3.uid));
    }

    #[test]
    fn tombstone_deletes_playlist_and_removed_track_without_resurrection() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = mk_spotify_track("sp1", "Keep Me");
        let t2 = mk_spotify_track("sp2", "Delete Me");

        laptop.upsert_track(&t1, None).unwrap();
        laptop.upsert_track(&t2, None).unwrap();
        let pl1 = laptop.create_playlist("Keep Playlist").unwrap();
        laptop.add_track_to_playlist(&pl1.id, &t1.uid).unwrap();
        laptop.add_track_to_playlist(&pl1.id, &t2.uid).unwrap();
        let pl2 = laptop.create_playlist("Delete Playlist").unwrap();

        // Sync baseline to iPhone.
        iphone
            .merge_sync_snapshot(&laptop.export_sync_snapshot().unwrap())
            .unwrap();
        assert_eq!(iphone.list_playlists().unwrap().len(), 2);

        std::thread::sleep(std::time::Duration::from_millis(5));

        // Laptop deletes pl2 and removes t2 from pl1.
        laptop.delete_playlist(&pl2.id).unwrap();
        laptop.remove_track_from_playlist(&pl1.id, 1).unwrap();

        // Sync Laptop -> iPhone: pl2 deleted, t2 removed from pl1.
        let s1 = iphone
            .merge_sync_snapshot(&laptop.export_sync_snapshot().unwrap())
            .unwrap();
        assert_eq!(s1.playlists_deleted, 1);
        assert_eq!(iphone.list_playlists().unwrap().len(), 1);
        let tracks = iphone.get_playlist_tracks(&pl1.id).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].uid, t1.uid);

        // Even if an older stale snapshot comes back, tombstones prevent resurrection.
        let mut stale_iphone_snap = iphone.export_sync_snapshot().unwrap();
        stale_iphone_snap.tombstones.clear();
        stale_iphone_snap.playlists.push(SyncPlaylistRecord {
            id: pl2.id.clone(),
            name: "Delete Playlist".into(),
            origin: "local_custom".into(),
            source_url: None,
            is_editable: true,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            tracks_updated_at_ms: 1_000,
            items: vec![],
        });
        laptop.merge_sync_snapshot(&stale_iphone_snap).unwrap();
        assert_eq!(laptop.list_playlists().unwrap().len(), 1);
    }

    #[test]
    fn preserves_desktop_local_tracks_when_merging_remote_changes_from_iphone() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let local_mp3 = mk_local_track(r"D:\Music\demo.mp3", "Local Demo");
        let sp1 = mk_spotify_track("sp1", "Cloud Song 1");
        let sp2 = mk_spotify_track("sp2", "Cloud Song 2");

        laptop.upsert_track(&local_mp3, Some(123)).unwrap();
        laptop.upsert_track(&sp1, None).unwrap();
        let pl = laptop.create_playlist("Hybrid Playlist").unwrap();
        laptop.add_track_to_playlist(&pl.id, &local_mp3.uid).unwrap();
        laptop.add_track_to_playlist(&pl.id, &sp1.uid).unwrap();

        // Export must omit local file track.
        let exported = laptop.export_sync_snapshot().unwrap();
        assert_eq!(exported.playlists[0].items.len(), 1);
        assert_eq!(exported.playlists[0].items[0].track_uid, sp1.uid);

        // iPhone imports and adds Cloud Song 2.
        iphone.merge_sync_snapshot(&exported).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        iphone.upsert_track(&sp2, None).unwrap();
        iphone.add_track_to_playlist(&pl.id, &sp2.uid).unwrap();

        // Laptop merges from iPhone: gets Cloud Song 2 AND keeps Local Demo intact!
        laptop
            .merge_sync_snapshot(&iphone.export_sync_snapshot().unwrap())
            .unwrap();
        let laptop_uids: Vec<String> = laptop
            .get_playlist_tracks(&pl.id)
            .unwrap()
            .into_iter()
            .map(|t| t.uid)
            .collect();
        assert_eq!(laptop_uids.len(), 3);
        assert!(laptop_uids.contains(&local_mp3.uid));
        assert!(laptop_uids.contains(&sp1.uid));
        assert!(laptop_uids.contains(&sp2.uid));
    }

    #[test]
    fn reorder_on_newer_device_propagates_cleanly() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = mk_spotify_track("sp1", "First");
        let t2 = mk_spotify_track("sp2", "Second");
        laptop.upsert_track(&t1, None).unwrap();
        laptop.upsert_track(&t2, None).unwrap();
        let pl = laptop.create_playlist("Ordered").unwrap();
        laptop.add_track_to_playlist(&pl.id, &t1.uid).unwrap();
        laptop.add_track_to_playlist(&pl.id, &t2.uid).unwrap();

        iphone
            .merge_sync_snapshot(&laptop.export_sync_snapshot().unwrap())
            .unwrap();

        std::thread::sleep(std::time::Duration::from_millis(5));
        laptop.reorder_playlist_track(&pl.id, 0, 1).unwrap();

        iphone
            .merge_sync_snapshot(&laptop.export_sync_snapshot().unwrap())
            .unwrap();
        let iphone_tracks = iphone.get_playlist_tracks(&pl.id).unwrap();
        assert_eq!(iphone_tracks[0].uid, t2.uid);
        assert_eq!(iphone_tracks[1].uid, t1.uid);
    }

    #[test]
    fn legacy_database_without_tracks_updated_at_migrates_cleanly() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("legacy.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE playlists (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    origin TEXT NOT NULL,
                    source_url TEXT,
                    is_editable INTEGER NOT NULL,
                    created_at INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO playlists VALUES ('p1', 'Legacy', 'local_custom', NULL, 1, 1700000000, 1700000500);
                "#,
            )
            .unwrap();
        }

        let db = Database::open(&db_path).unwrap();
        let snap = db.export_sync_snapshot().unwrap();
        assert_eq!(snap.playlists.len(), 1);
        assert_eq!(snap.playlists[0].created_at_ms, 1_700_000_000_000);
        assert_eq!(snap.playlists[0].updated_at_ms, 1_700_000_500_000);
        assert_eq!(snap.playlists[0].tracks_updated_at_ms, 1_700_000_500_000);
    }

    #[test]
    fn smart_dedup_merges_same_source_url_and_same_name_playlists_without_duplicates() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = mk_spotify_track("sp1", "Song 1");
        let t2 = mk_spotify_track("sp2", "Song 2");
        let t3 = mk_spotify_track("sp3", "Song 3");

        // Independently imported same Spotify playlist URL (with different ?si= query strings -> different UUIDs).
        let pc_imp = laptop
            .upsert_imported_spotify_playlist(
                "Galau Night",
                "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=pc111",
                std::slice::from_ref(&t1),
            )
            .unwrap();
        let ios_imp = iphone
            .upsert_imported_spotify_playlist(
                "Galau Night",
                "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=ios999",
                &[t1.clone(), t2.clone()],
            )
            .unwrap();
        assert_ne!(pc_imp.id, ios_imp.id);

        // Independently created custom playlist with same name (case/whitespace variation -> different UUIDs).
        laptop.upsert_track(&t1, None).unwrap();
        let pc_custom = laptop.create_playlist("Road Trip").unwrap();
        laptop.add_track_to_playlist(&pc_custom.id, &t1.uid).unwrap();

        iphone.upsert_track(&t3, None).unwrap();
        let ios_custom = iphone.create_playlist("  road  trip ").unwrap();
        iphone.add_track_to_playlist(&ios_custom.id, &t3.uid).unwrap();
        assert_ne!(pc_custom.id, ios_custom.id);

        // iPhone merges PC snapshot -> must collapse into 2 playlists total (PC's canonical IDs), zero duplicates!
        let pc_snap = laptop.export_sync_snapshot().unwrap();
        let summary = iphone.merge_sync_snapshot(&pc_snap).unwrap();
        assert_eq!(summary.playlists_deleted, 2);

        let ios_lists = iphone.list_playlists().unwrap();
        assert_eq!(ios_lists.len(), 2);
        let ids: HashSet<String> = ios_lists.iter().map(|p| p.id.clone()).collect();
        assert!(ids.contains(&pc_imp.id));
        assert!(ids.contains(&pc_custom.id));

        // Combined tracks preserved without losing iPhone's extra tracks.
        let imp_tracks: HashSet<String> = iphone
            .get_playlist_tracks(&pc_imp.id)
            .unwrap()
            .into_iter()
            .map(|t| t.uid)
            .collect();
        assert_eq!(imp_tracks.len(), 2);
        assert!(imp_tracks.contains(&t1.uid));
        assert!(imp_tracks.contains(&t2.uid));

        let custom_tracks: HashSet<String> = iphone
            .get_playlist_tracks(&pc_custom.id)
            .unwrap()
            .into_iter()
            .map(|t| t.uid)
            .collect();
        assert_eq!(custom_tracks.len(), 2);
        assert!(custom_tracks.contains(&t1.uid));
        assert!(custom_tracks.contains(&t3.uid));
    }

    #[test]
    fn replace_with_sync_snapshot_matches_remote_exactly_and_preserves_offline_tracks() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = mk_spotify_track("sp1", "PC Track 1");
        let t2 = mk_spotify_track("sp2", "iPhone Extra Track");

        laptop.upsert_track(&t1, None).unwrap();
        let pc_pl = laptop.create_playlist("PC Master").unwrap();
        laptop.add_track_to_playlist(&pc_pl.id, &t1.uid).unwrap();

        // iPhone has its own old playlist + downloaded offline audio for t1.
        iphone.upsert_track(&t1, None).unwrap();
        iphone.upsert_track(&t2, None).unwrap();
        iphone
            .upsert_offline_track(&t1, "/var/mobile/offline/sp1.m4a", 4_200_000, "audio/mp4")
            .unwrap();
        let ios_old = iphone.create_playlist("Old iPhone Playlist").unwrap();
        iphone.add_track_to_playlist(&ios_old.id, &t2.uid).unwrap();

        let summary = iphone
            .replace_with_sync_snapshot(&laptop.export_sync_snapshot().unwrap())
            .unwrap();
        assert!(summary.local_changed);
        assert!(!summary.remote_needs_push);
        assert_eq!(summary.playlists_added, 1);
        assert_eq!(summary.playlists_deleted, 1);

        let ios_lists = iphone.list_playlists().unwrap();
        assert_eq!(ios_lists.len(), 1);
        assert_eq!(ios_lists[0].id, pc_pl.id);
        assert_eq!(ios_lists[0].name, "PC Master");

        // Offline track record must remain 100% intact!
        let offline = iphone.get_offline_track(&t1.uid).unwrap();
        assert!(offline.is_some());
        assert_eq!(offline.unwrap().file_size_bytes, 4_200_000);
    }

    #[test]
    fn force_push_tombstones_remove_obsolete_remote_duplicates_on_peers() {
        let laptop = Database::open_in_memory().unwrap();
        let iphone = Database::open_in_memory().unwrap();

        let t1 = mk_spotify_track("sp1", "Shared Track");
        laptop.upsert_track(&t1, None).unwrap();
        let pc_pl = laptop.create_playlist("Clean Playlist").unwrap();
        laptop.add_track_to_playlist(&pc_pl.id, &t1.uid).unwrap();

        // Simulate a bloated cloud snapshot containing both PC's playlist and a stale duplicate.
        iphone.upsert_track(&t1, None).unwrap();
        iphone
            .merge_sync_snapshot(&laptop.export_sync_snapshot().unwrap())
            .unwrap();
        let dup_pl = iphone.create_playlist("Duplicate Old").unwrap();
        iphone.add_track_to_playlist(&dup_pl.id, &t1.uid).unwrap();
        let bloated_cloud = iphone.export_sync_snapshot().unwrap();
        assert_eq!(bloated_cloud.playlists.len(), 2);

        // Laptop prepares for ForcePush against bloated_cloud -> records tombstone for dup_pl.
        let recorded = laptop
            .record_tombstones_for_removed_remote_entries(&bloated_cloud)
            .unwrap();
        assert!(recorded >= 1);

        // Laptop exports authoritative snapshot; iPhone does a normal merge -> dup_pl disappears!
        let forced_snap = laptop.export_sync_snapshot().unwrap();
        iphone.merge_sync_snapshot(&forced_snap).unwrap();
        let ios_lists = iphone.list_playlists().unwrap();
        assert_eq!(ios_lists.len(), 1);
        assert_eq!(ios_lists[0].id, pc_pl.id);
    }
}
