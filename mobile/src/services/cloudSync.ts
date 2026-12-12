import * as SecureStore from 'expo-secure-store';
import { LumeCore } from '../../modules/lume-core';
import type { CloudSyncMode, CloudSyncReportDto, ParsedSyncCodeDto } from '../types';

const SYNC_CODE_STORAGE_KEY = 'lume.cloud_sync.code.v1';
const SYNC_META_STORAGE_KEY = 'lume.cloud_sync.meta.v1';

export interface StoredSyncMeta {
  lastSyncedAtMs: number;
  lastRevision: number;
  lastSummary: string;
}

export async function loadSavedSyncCode(): Promise<string | null> {
  try {
    const val = await SecureStore.getItemAsync(SYNC_CODE_STORAGE_KEY);
    return val && val.trim().length > 0 ? val.trim() : null;
  } catch {
    return null;
  }
}

export async function saveSyncCode(code: string): Promise<ParsedSyncCodeDto> {
  const trimmed = code.trim();
  const parsed = await LumeCore.parseSyncCode(trimmed);
  await SecureStore.setItemAsync(SYNC_CODE_STORAGE_KEY, trimmed);
  return parsed;
}

export async function clearSavedSyncCode(): Promise<void> {
  await Promise.all([
    SecureStore.deleteItemAsync(SYNC_CODE_STORAGE_KEY).catch(() => {}),
    SecureStore.deleteItemAsync(SYNC_META_STORAGE_KEY).catch(() => {}),
  ]);
}

export async function loadSyncMeta(): Promise<StoredSyncMeta | null> {
  try {
    const raw = await SecureStore.getItemAsync(SYNC_META_STORAGE_KEY);
    if (!raw) return null;
    return JSON.parse(raw) as StoredSyncMeta;
  } catch {
    return null;
  }
}

export async function saveSyncMeta(meta: StoredSyncMeta): Promise<void> {
  try {
    await SecureStore.setItemAsync(SYNC_META_STORAGE_KEY, JSON.stringify(meta));
  } catch {
    // Best-effort metadata persistence.
  }
}

export function formatSyncSummary(
  report: CloudSyncReportDto,
  mode: CloudSyncMode = 'merge'
): string {
  const parts: string[] = [];
  if (report.playlists_added > 0) parts.push(`+${report.playlists_added} playlist`);
  if (report.playlists_updated > 0) parts.push(`${report.playlists_updated} diperbarui`);
  if (report.playlists_deleted > 0) parts.push(`-${report.playlists_deleted} dihapus`);

  const dir =
    mode === 'pull_replace'
      ? 'Disamakan mengikuti Cloud'
      : mode === 'force_push'
        ? 'Cloud ditimpa dari perangkat ini'
        : report.pulled && report.pushed
          ? 'Sinkron dua arah'
          : report.pulled
            ? 'Diperbarui dari cloud'
            : report.pushed
              ? 'Dikirim ke cloud'
              : 'Sudah sinkron';

  return parts.length > 0
    ? `${dir} (${parts.join(', ')}) • rev #${report.revision}`
    : `${dir} • rev #${report.revision}`;
}

let inFlightSync: Promise<CloudSyncReportDto | null> | null = null;

/**
 * Runs an E2EE cloud playlist sync round-trip against the configured Cloudflare Workers + D1 relay.
 * Coalesces concurrent background `merge` calls; explicit `pull_replace` / `force_push` calls wait
 * for any in-flight sync to finish before executing.
 */
export async function runCloudPlaylistSync(
  mode: CloudSyncMode = 'merge'
): Promise<CloudSyncReportDto | null> {
  if (!LumeCore.isAvailable()) return null;
  const code = await loadSavedSyncCode();
  if (!code) return null;

  if (inFlightSync) {
    if (mode === 'merge') {
      return inFlightSync;
    }
    await inFlightSync.catch(() => {});
  }

  inFlightSync = (async () => {
    const report = await LumeCore.syncPlaylistsCloud(code, mode);
    await saveSyncMeta({
      lastSyncedAtMs: report.synced_at_ms,
      lastRevision: report.revision,
      lastSummary: formatSyncSummary(report, mode),
    });
    return report;
  })().finally(() => {
    inFlightSync = null;
  });

  return inFlightSync;
}
