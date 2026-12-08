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
        let raw_playlists: Vec<(String, String, String, Option<String>, bool, i64, i64, i64)> =
            pl_stmt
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
    /// - Preserves any `TrackSource::Local` tracks already present inside Desktop playlists.
    /// - Honors playlist and track tombstones without resurrecting deleted entries.
    /// - Preserves concurrent track additions made offline on both devices.
    pub fn merge_sync_snapshot(&self, remote: &SyncSnapshot) -> Result<MergeSummary, StorageError> {
        let local = self.export_sync_snapshot()?;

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

        // 2. Build lookup maps for local & remote playlists and tracks.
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

        let mut all_playlist_ids: Vec<String> = local_pl_map
            .keys()
            .chain(remote_pl_map.keys())
            .map(|s| (*s).to_string())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        all_playlist_ids.sort();

        // Snapshot any Desktop `TrackSource::Local` items inside each existing local playlist so
        // they are never erased when rewriting `playlist_tracks`.
        let mut preserved_local_items: HashMap<String, Vec<(String, i64)>> = HashMap::new();
        {
            let mut stmt = self.connection().prepare(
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
                preserved_local_items
                    .entry(pl_id)
                    .or_default()
                    .push((uid, added_at));
            }
        }

        let mut summary = MergeSummary::default();
        let mut final_playlists: BTreeMap<String, SyncPlaylistRecord> = BTreeMap::new();
        let mut playlists_to_delete: Vec<String> = Vec::new();
        let mut tracks_needed_from_remote: HashSet<String> = HashSet::new();

        for pl_id in &all_playlist_ids {
            let local_pl = local_pl_map.get(pl_id.as_str()).copied();
            let remote_pl = remote_pl_map.get(pl_id.as_str()).copied();
            let pl_deleted_at = merged_tombstones
                .get(&("playlist".to_string(), pl_id.clone()))
                .copied()
                .unwrap_or(0);

            match (local_pl, remote_pl) {
                (Some(lp), Some(rp)) => {
                    let latest_edit = lp
                        .updated_at_ms
                        .max(lp.tracks_updated_at_ms)
                        .max(rp.updated_at_ms)
                        .max(rp.tracks_updated_at_ms);
                    if pl_deleted_at >= latest_edit && pl_deleted_at > 0 {
                        playlists_to_delete.push(pl_id.clone());
                        summary.playlists_deleted += 1;
                        summary.local_changed = true;
                        continue;
                    }

                    let (name, origin, source_url, is_editable) =
                        if rp.updated_at_ms > lp.updated_at_ms {
                            (
                                rp.name.clone(),
                                rp.origin.clone(),
                                rp.source_url.clone(),
                                rp.is_editable,
                            )
                        } else {
                            (
                                lp.name.clone(),
                                lp.origin.clone(),
                                lp.source_url.clone(),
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

                    if &merged != lp {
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
                        now_epoch_ms(),
                    ],
                )?;
                summary.tracks_upserted += 1;
            }
        }

        // Delete playlists killed by tombstones.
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
                // Only insert if the track row exists in `tracks` (guards FK constraint).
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
}
