import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { AppState } from 'react-native';
import { createAudioPlayer, setAudioModeAsync, type AudioPlayer } from 'expo-audio';
import { File as ExpoFile, Paths } from 'expo-file-system';
import * as Haptics from 'expo-haptics';
import * as SecureStore from 'expo-secure-store';
import { LumeCore } from '../../modules/lume-core';
import { runCloudPlaylistSync } from '../services/cloudSync';
import {
  DEFAULT_PALETTE,
  isTrackPlayableOffline,
  type AudioQuality,
  type CloudSyncMode,
  type CloudSyncReportDto,
  type DynamicPaletteDto,
  type LyricsData,
  type NetworkConnectionType,
  type OfflineEntryDto,
  type PlayableStreamDto,
  type Playlist,
  type RepeatMode,
  type ShuffleMode,
  type Track,
  trackArtistDisplay,
} from '../types';
import { optimizeArtworkUrl } from '../utils/artworkUrl';
import {
  countUpcomingSmartTracks,
  interleaveSmartRecommendations,
  pickSmartSeeds,
  stripSmartTracksFromQueue,
} from '../utils/smartShuffle';

const KEY_DYNAMIC_THEME = 'lume_dynamic_theme_enabled';
const KEY_MANUAL_OFFLINE = 'lume_manual_offline_mode';
const KEY_AUDIO_QUALITY = 'lume_audio_quality_v1';
const KEY_WIFI_ONLY_BG = 'lume_wifi_only_background_v1';
const KEY_AUTO_CELLULAR_SAVER = 'lume_auto_cellular_saver_v1';

const cellularSaverStore = {
  active: false,
  listeners: new Set<() => void>(),
};

function publishCellularSaver(active: boolean): void {
  if (cellularSaverStore.active === active) return;
  cellularSaverStore.active = active;
  cellularSaverStore.listeners.forEach((listener) => listener());
}

function subscribeCellularSaver(listener: () => void): () => void {
  cellularSaverStore.listeners.add(listener);
  return () => {
    cellularSaverStore.listeners.delete(listener);
  };
}

function getCellularSaverSnapshot(): boolean {
  return cellularSaverStore.active;
}

/**
 * Isolated selector for whether Cellular Data Saver is currently active.
 * Backed by `useSyncExternalStore` so `ArtworkImage` rows never re-render on playback ticks.
 */
export function useCellularDataSaver(): boolean {
  return useSyncExternalStore(
    subscribeCellularSaver,
    getCellularSaverSnapshot,
    getCellularSaverSnapshot
  );
}

export interface PlaybackProgressSnapshot {
  positionMs: number;
  durationMs: number;
}

const progressStore = {
  snapshot: { positionMs: 0, durationMs: 0 } as PlaybackProgressSnapshot,
  listeners: new Set<() => void>(),
};

function publishProgress(positionMs: number, durationMs: number): void {
  const prev = progressStore.snapshot;
  if (prev.positionMs === positionMs && prev.durationMs === durationMs) {
    return;
  }
  progressStore.snapshot = { positionMs, durationMs };
  progressStore.listeners.forEach((listener) => listener());
}

function subscribeProgress(listener: () => void): () => void {
  progressStore.listeners.add(listener);
  return () => {
    progressStore.listeners.delete(listener);
  };
}

function getProgressSnapshot(): PlaybackProgressSnapshot {
  return progressStore.snapshot;
}

/**
 * Isolated 20Hz playback-progress hook backed by `useSyncExternalStore`.
 * Only progress bars & synced lyrics subscribe to this — keeping every other
 * screen (Home, Library, Explore, Offline, TrackRow) at 0 renders/sec during playback.
 */
export function usePlaybackProgress(): PlaybackProgressSnapshot {
  return useSyncExternalStore(subscribeProgress, getProgressSnapshot, getProgressSnapshot);
}

export interface BatchDownloadState {
  playlistName: string;
  total: number;
  completed: number;
  skipped: number;
  failed: number;
  currentTitle: string;
  active: boolean;
  statusNote: string | null;
}

function sanitizeErrorMessage(raw: string): string {
  const cleaned = raw
    .replace(/https?:\/\/\S+/g, '[stream-url]')
    .replace(/^LumeCore\.LumeFfiError\.\w+\(message:\s*"?/, '')
    .replace(/"?\)$/, '')
    .trim();
  return cleaned.length > 180 ? cleaned.slice(0, 177) + '...' : cleaned;
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function fisherYatesShuffle<T>(items: T[]): T[] {
  const arr = [...items];
  for (let i = arr.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [arr[i], arr[j]] = [arr[j], arr[i]];
  }
  return arr;
}

export type SleepTimerMode = 'off' | 'minutes' | 'end_of_track';

export interface TrackMenuContext {
  playlistId: string;
  position: number;
  playlistName: string;
  onRemoved?: () => void;
}

interface PersistedSession {
  currentTrack: Track | null;
  queue: Track[];
  originalQueue: Track[];
  queueIndex: number;
  positionMs: number;
  shuffle: boolean;
  shuffleMode?: ShuffleMode;
  smartTrackUids?: string[];
  repeat: RepeatMode;
}

const PREFETCH_TTL_MS = 12 * 60 * 1000;
const PREFETCH_MIN_PLAYED_MS = 12_000;
const MAX_PERSISTED_QUEUE = 250;

function getSessionFile(): ExpoFile {
  return new ExpoFile(Paths.document, 'lume_session_v1.json');
}

export interface OfflineNotice {
  id: number;
  message: string;
}

interface PlayerContextValue {
  currentTrack: Track | null;
  currentStream: PlayableStreamDto | null;
  queue: Track[];
  queueIndex: number;
  isPlaying: boolean;
  isBuffering: boolean;
  isDeviceOffline: boolean;
  manualOfflineMode: boolean;
  isOfflineMode: boolean;
  connectionType: NetworkConnectionType;
  offlineNotice: OfflineNotice | null;
  shuffle: boolean;
  shuffleMode: ShuffleMode;
  smartTrackUids: Set<string>;
  smartShuffleLoading: boolean;
  repeat: RepeatMode;
  sleepTimerMode: SleepTimerMode;
  sleepTimerEndMs: number | null;
  lyrics: LyricsData | null;
  lyricsLoading: boolean;
  likedTracks: Track[];
  likedUids: Set<string>;
  playlists: Playlist[];
  playlistOfflineCounts: Record<string, number>;
  offlineUids: Set<string>;
  downloadingUids: Set<string>;
  offlineEntries: OfflineEntryDto[];
  offlineBytes: number;
  missingOfflineCoverCount: number;
  backfillingCovers: boolean;
  batchDownload: BatchDownloadState | null;
  palette: DynamicPaletteDto;
  dynamicThemeEnabled: boolean;
  audioQuality: AudioQuality;
  effectiveAudioQuality: AudioQuality;
  autoCellularDataSaver: boolean;
  isCellularSaverActive: boolean;
  wifiOnlyBackground: boolean;
  menuTrack: Track | null;
  menuTrackContext: TrackMenuContext | null;
  errorMessage: string | null;
  playTrack: (
    track: Track,
    newQueue?: Track[],
    forceRematch?: boolean,
    overrideShuffle?: boolean
  ) => Promise<void>;
  playNext: (track: Track) => void;
  addToQueue: (track: Track) => void;
  removeFromQueue: (index: number) => void;
  reorderQueue: (fromIndex: number, toIndex: number) => void;
  jumpToQueueIndex: (index: number) => Promise<void>;
  clearUpcomingQueue: () => void;
  togglePlayPause: () => void;
  nextTrack: () => Promise<void>;
  previousTrack: () => Promise<void>;
  seekToMs: (ms: number) => Promise<void>;
  toggleShuffle: () => void;
  cycleRepeat: () => void;
  setSleepTimerMinutes: (minutes: number) => void;
  setSleepTimerEndOfTrack: () => void;
  cancelSleepTimer: () => void;
  toggleLikeCurrent: () => Promise<void>;
  toggleLikeTrack: (track: Track) => Promise<boolean>;
  refreshLibraryState: () => Promise<void>;
  syncCloudPlaylistsNow: (
    silent?: boolean,
    mode?: CloudSyncMode
  ) => Promise<CloudSyncReportDto | null>;
  scheduleCloudPlaylistSync: () => void;
  downloadOffline: (track: Track) => Promise<void>;
  downloadPlaylistOffline: (playlistName: string, tracks: Track[]) => Promise<void>;
  cancelBatchDownload: () => void;
  removeOffline: (trackUid: string) => Promise<void>;
  clearAllOffline: () => Promise<void>;
  refreshOfflineCache: () => Promise<void>;
  backfillOfflineCoversNow: (isAuto?: boolean) => Promise<void>;
  refreshLyrics: () => Promise<void>;
  ensureLyricsLoaded: () => void;
  setDynamicThemeEnabled: (enabled: boolean) => Promise<void>;
  setAudioQuality: (quality: AudioQuality) => Promise<void>;
  setAutoCellularDataSaver: (enabled: boolean) => Promise<void>;
  setWifiOnlyBackground: (enabled: boolean) => Promise<void>;
  setManualOfflineMode: (enabled: boolean) => Promise<void>;
  notifyOffline: (message?: string) => void;
  clearOfflineNotice: () => void;
  openTrackMenu: (track: Track, context?: TrackMenuContext) => void;
  closeTrackMenu: () => void;
  clearError: () => void;
}

const PlayerContext = createContext<PlayerContextValue | null>(null);

export function PlayerProvider({ children }: { children: React.ReactNode }) {
  const playerRef = useRef<AudioPlayer | null>(null);
  const loadGenRef = useRef(0);
  const finishedHandledForGenRef = useRef(-1);

  const [queue, setQueue] = useState<Track[]>([]);
  const [queueIndex, setQueueIndex] = useState(-1);
  const [currentTrack, setCurrentTrack] = useState<Track | null>(null);
  const [currentStream, setCurrentStream] = useState<PlayableStreamDto | null>(null);
  const [isPlaying, setIsPlaying] = useState(false);
  const [isBuffering, setIsBuffering] = useState(false);
  const [isDeviceOffline, setIsDeviceOffline] = useState<boolean>(() => {
    const snap = LumeCore.getNetworkStatus();
    return Boolean(snap.ready && snap.isOffline);
  });
  const [connectionType, setConnectionType] = useState<NetworkConnectionType>(() => {
    const snap = LumeCore.getNetworkStatus();
    return snap.connectionType ?? 'unknown';
  });
  const [isMeteredNetwork, setIsMeteredNetwork] = useState<boolean>(() => {
    const snap = LumeCore.getNetworkStatus();
    return Boolean(
      snap.connectionType === 'cellular' || snap.isExpensive || snap.isConstrained
    );
  });
  const connectionTypeRef = useRef<NetworkConnectionType>(connectionType);
  connectionTypeRef.current = connectionType;
  const isMeteredNetworkRef = useRef<boolean>(isMeteredNetwork);
  isMeteredNetworkRef.current = isMeteredNetwork;
  const [manualOfflineMode, setManualOfflineModeState] = useState(false);
  const [audioQuality, setAudioQualityState] = useState<AudioQuality>('standard');
  const [autoCellularDataSaver, setAutoCellularDataSaverState] = useState(true);
  const [wifiOnlyBackground, setWifiOnlyBackgroundState] = useState(true);
  const wifiOnlyBackgroundRef = useRef(true);
  wifiOnlyBackgroundRef.current = wifiOnlyBackground;
  const [offlineNotice, setOfflineNotice] = useState<OfflineNotice | null>(null);
  const offlineNoticeSeqRef = useRef(0);
  const offlineNoticeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const isOfflineMode = isDeviceOffline || manualOfflineMode;
  const isOfflineModeRef = useRef(isOfflineMode);
  isOfflineModeRef.current = isOfflineMode;
  const isCellularSaverActive = !isOfflineMode && autoCellularDataSaver && isMeteredNetwork;
  const isCellularSaverActiveRef = useRef(isCellularSaverActive);
  isCellularSaverActiveRef.current = isCellularSaverActive;
  const effectiveAudioQuality: AudioQuality = isCellularSaverActive ? 'low' : audioQuality;
  const effectiveAudioQualityRef = useRef<AudioQuality>(effectiveAudioQuality);
  effectiveAudioQualityRef.current = effectiveAudioQuality;
  const appliedAudioQualityRef = useRef<AudioQuality | null>(null);
  const lyricsFetchedForGenRef = useRef(-1);
  const [shuffleMode, setShuffleMode] = useState<ShuffleMode>('off');
  const shuffle = shuffleMode !== 'off';
  const [smartTrackUids, setSmartTrackUids] = useState<Set<string>>(new Set());
  const [smartShuffleLoading, setSmartShuffleLoading] = useState(false);
  const [repeat, setRepeat] = useState<RepeatMode>('all');
  const [sleepTimerMode, setSleepTimerMode] = useState<SleepTimerMode>('off');
  const [sleepTimerEndMs, setSleepTimerEndMs] = useState<number | null>(null);
  const [lyrics, setLyrics] = useState<LyricsData | null>(null);
  const [lyricsLoading, setLyricsLoading] = useState(false);
  const [likedTracks, setLikedTracks] = useState<Track[]>([]);
  const [playlists, setPlaylists] = useState<Playlist[]>([]);
  const [playlistOfflineCounts, setPlaylistOfflineCounts] = useState<Record<string, number>>({});
  const [offlineEntries, setOfflineEntries] = useState<OfflineEntryDto[]>([]);
  const [offlineBytes, setOfflineBytes] = useState(0);
  const [missingOfflineCoverCount, setMissingOfflineCoverCount] = useState(0);
  const [backfillingCovers, setBackfillingCovers] = useState(false);
  const missingOfflineCoverCountRef = useRef(0);
  const backfillRunningRef = useRef(false);
  const [downloadingUids, setDownloadingUids] = useState<Set<string>>(new Set());
  const [batchDownload, setBatchDownload] = useState<BatchDownloadState | null>(null);
  const batchCancelRef = useRef(false);
  const batchRunningRef = useRef(false);
  const [palette, setPalette] = useState<DynamicPaletteDto>(DEFAULT_PALETTE);
  const [dynamicThemeEnabled, setDynamicThemeEnabledState] = useState(true);
  const [menuTrack, setMenuTrack] = useState<Track | null>(null);
  const [menuTrackContext, setMenuTrackContext] = useState<TrackMenuContext | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const queueRef = useRef(queue);
  const originalQueueRef = useRef<Track[]>([]);
  const queueIndexRef = useRef(queueIndex);
  const shuffleModeRef = useRef<ShuffleMode>(shuffleMode);
  const shuffleRef = useRef(shuffle);
  const smartTrackUidsRef = useRef<Set<string>>(smartTrackUids);
  const smartFetchGenRef = useRef(0);
  const smartFetchingRef = useRef(false);
  const offlineSmartWarnedRef = useRef(false);
  const repeatRef = useRef(repeat);
  const sleepTimerModeRef = useRef<SleepTimerMode>(sleepTimerMode);
  const sleepTimerEndMsRef = useRef<number | null>(sleepTimerEndMs);
  const isPlayingRef = useRef(isPlaying);
  const isBufferingRef = useRef(isBuffering);
  const currentTrackRef = useRef(currentTrack);
  const currentStreamRef = useRef<PlayableStreamDto | null>(currentStream);
  const effectiveDurationRef = useRef(0);
  const dynamicThemeEnabledRef = useRef(dynamicThemeEnabled);
  const prefetchCacheRef = useRef<
    Map<string, { stream: PlayableStreamDto; expiresAtMs: number }>
  >(new Map());
  const prefetchedForGenRef = useRef(-1);
  const sessionRestoredRef = useRef(false);

  queueRef.current = queue;
  queueIndexRef.current = queueIndex;
  shuffleModeRef.current = shuffleMode;
  shuffleRef.current = shuffle;
  smartTrackUidsRef.current = smartTrackUids;
  repeatRef.current = repeat;
  sleepTimerModeRef.current = sleepTimerMode;
  sleepTimerEndMsRef.current = sleepTimerEndMs;
  isPlayingRef.current = isPlaying;
  isBufferingRef.current = isBuffering;
  currentTrackRef.current = currentTrack;
  currentStreamRef.current = currentStream;
  dynamicThemeEnabledRef.current = dynamicThemeEnabled;

  const persistSessionNow = useCallback(() => {
    if (!sessionRestoredRef.current) return;
    try {
      const payload: PersistedSession = {
        currentTrack: currentTrackRef.current,
        queue: queueRef.current.slice(0, MAX_PERSISTED_QUEUE),
        originalQueue: originalQueueRef.current.slice(0, MAX_PERSISTED_QUEUE),
        queueIndex: queueIndexRef.current,
        positionMs: progressStore.snapshot.positionMs,
        shuffle: shuffleRef.current,
        shuffleMode: shuffleModeRef.current,
        smartTrackUids: Array.from(smartTrackUidsRef.current),
        repeat: repeatRef.current,
      };
      const file = getSessionFile();
      if (!file.exists) {
        file.create({ overwrite: true });
      }
      void file.write(JSON.stringify(payload)).catch(() => {});
    } catch {
      // Best-effort session persistence.
    }
  }, []);

  const likedUids = useMemo(
    () => new Set(likedTracks.map((t) => t.uid)),
    [likedTracks]
  );

  const offlineUids = useMemo(
    () => new Set(offlineEntries.map((item) => item.track.uid)),
    [offlineEntries]
  );
  const offlineUidsRef = useRef<Set<string>>(offlineUids);
  offlineUidsRef.current = offlineUids;

  const clearOfflineNotice = useCallback(() => {
    if (offlineNoticeTimerRef.current) {
      clearTimeout(offlineNoticeTimerRef.current);
      offlineNoticeTimerRef.current = null;
    }
    setOfflineNotice(null);
  }, []);

  const notifyOffline = useCallback((message?: string) => {
    const nextId = ++offlineNoticeSeqRef.current;
    const text =
      message?.trim() ||
      'Lagu atau fitur ini membutuhkan koneksi internet. Putar lagu yang sudah diunduh di tab Offline.';
    setOfflineNotice({ id: nextId, message: text });
    if (offlineNoticeTimerRef.current) {
      clearTimeout(offlineNoticeTimerRef.current);
    }
    offlineNoticeTimerRef.current = setTimeout(() => {
      setOfflineNotice((cur) => (cur?.id === nextId ? null : cur));
      offlineNoticeTimerRef.current = null;
    }, 3400);
    Haptics.notificationAsync(Haptics.NotificationFeedbackType.Warning).catch(() => {});
  }, []);

  const setManualOfflineMode = useCallback(async (enabled: boolean) => {
    setManualOfflineModeState(enabled);
    isOfflineModeRef.current = enabled || isDeviceOffline;
    await SecureStore.setItemAsync(KEY_MANUAL_OFFLINE, enabled ? '1' : '0').catch(() => {});
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, [isDeviceOffline]);

  const setAudioQuality = useCallback(async (quality: AudioQuality) => {
    setAudioQualityState(quality);
    prefetchCacheRef.current.clear();
    await SecureStore.setItemAsync(KEY_AUDIO_QUALITY, quality).catch(() => {});
    const target: AudioQuality = isCellularSaverActiveRef.current ? 'low' : quality;
    effectiveAudioQualityRef.current = target;
    if (LumeCore.isAvailable()) {
      await LumeCore.setAudioQuality(target)
        .then(() => {
          appliedAudioQualityRef.current = target;
        })
        .catch(() => {});
    }
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const setAutoCellularDataSaver = useCallback(async (enabled: boolean) => {
    setAutoCellularDataSaverState(enabled);
    prefetchCacheRef.current.clear();
    await SecureStore.setItemAsync(KEY_AUTO_CELLULAR_SAVER, enabled ? '1' : '0').catch(() => {});
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const setWifiOnlyBackground = useCallback(async (enabled: boolean) => {
    setWifiOnlyBackgroundState(enabled);
    wifiOnlyBackgroundRef.current = enabled;
    await SecureStore.setItemAsync(KEY_WIFI_ONLY_BG, enabled ? '1' : '0').catch(() => {});
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const updateDynamicPalette = useCallback(async (artworkRef: string | null) => {
    if (!dynamicThemeEnabledRef.current || !artworkRef || !LumeCore.isAvailable()) {
      setPalette(DEFAULT_PALETTE);
      return;
    }
    try {
      const extracted = await LumeCore.extractPalette(artworkRef);
      setPalette(extracted);
    } catch {
      setPalette(DEFAULT_PALETTE);
    }
  }, []);

  const refreshOfflineCache = useCallback(async () => {
    if (!LumeCore.isAvailable()) return;
    try {
      const [entries, bytes, counts, coverStatus] = await Promise.all([
        LumeCore.listOfflineTracks(),
        LumeCore.offlineStorageBytes(),
        LumeCore.listPlaylistOfflineCounts().catch(() => ({})),
        LumeCore.backfillOfflineCovers(0).catch(() => null),
      ]);
      setOfflineEntries(entries);
      setOfflineBytes(bytes);
      setPlaylistOfflineCounts(counts);
      if (coverStatus) {
        missingOfflineCoverCountRef.current = coverStatus.remaining;
        setMissingOfflineCoverCount(coverStatus.remaining);
      }

      // Sync freshly resolved local `file://` covers into restored/active track & queue
      // (heals stale container UUID artwork URIs or upgrades HTTPS art for Airplane Mode).
      const localArtMap = new Map<string, string>();
      for (const entry of entries) {
        const ref = entry.track.artwork_ref;
        if (ref && ref.startsWith('file://')) {
          localArtMap.set(entry.track.uid, ref);
        }
      }
      if (localArtMap.size > 0) {
        const cur = currentTrackRef.current;
        if (cur) {
          const freshArt = localArtMap.get(cur.uid);
          if (freshArt && freshArt !== cur.artwork_ref) {
            const updatedCur = { ...cur, artwork_ref: freshArt };
            currentTrackRef.current = updatedCur;
            setCurrentTrack((prev) =>
              prev && prev.uid === cur.uid ? { ...prev, artwork_ref: freshArt } : prev
            );
            void updateDynamicPalette(freshArt);
          }
        }
        setQueue((prev) => {
          let changed = false;
          const next = prev.map((t) => {
            const freshArt = localArtMap.get(t.uid);
            if (freshArt && freshArt !== t.artwork_ref) {
              changed = true;
              return { ...t, artwork_ref: freshArt };
            }
            return t;
          });
          if (changed) {
            queueRef.current = next;
          }
          return changed ? next : prev;
        });
      }
    } catch {
      // Non-fatal on cold start.
    }
  }, [updateDynamicPalette]);

  const backfillOfflineCoversNow = useCallback(async (isAuto = false) => {
    if (!LumeCore.isAvailable() || backfillRunningRef.current) return;
    if (isAuto && wifiOnlyBackgroundRef.current && isMeteredNetworkRef.current) {
      return;
    }
    backfillRunningRef.current = true;
    setBackfillingCovers(true);
    try {
      for (let round = 0; round < 20; round++) {
        const res = await LumeCore.backfillOfflineCovers(36);
        missingOfflineCoverCountRef.current = res.remaining;
        setMissingOfflineCoverCount(res.remaining);
        if (res.cached > 0) {
          await refreshOfflineCache();
        }
        if (res.remaining === 0 || res.network_failed || res.cached === 0) {
          break;
        }
      }
    } catch {
      // Best-effort background cover cache; silently stops when offline.
    } finally {
      backfillRunningRef.current = false;
      setBackfillingCovers(false);
    }
  }, [refreshOfflineCache]);

  const refreshLibraryState = useCallback(async () => {
    if (!LumeCore.isAvailable()) return;
    try {
      const [liked, pls, counts] = await Promise.all([
        LumeCore.listLikedTracks(),
        LumeCore.listPlaylists(),
        LumeCore.listPlaylistOfflineCounts().catch(() => ({})),
      ]);
      setLikedTracks(liked);
      setPlaylists(pls);
      setPlaylistOfflineCounts(counts);
    } catch {
      // Non-fatal on cold start.
    }
  }, []);

  const cloudSyncDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const syncCloudPlaylistsNow = useCallback(
    async (
      silent = true,
      mode: CloudSyncMode = 'merge'
    ): Promise<CloudSyncReportDto | null> => {
      if (!LumeCore.isAvailable() || isOfflineModeRef.current) {
        return null;
      }
      if (
        silent &&
        mode === 'merge' &&
        wifiOnlyBackgroundRef.current &&
        isMeteredNetworkRef.current
      ) {
        return null;
      }
      try {
        const report = await runCloudPlaylistSync(mode);
        if (report?.local_changed || mode === 'pull_replace') {
          await refreshLibraryState();
        }
        return report;
      } catch (err) {
        if (!silent) {
          throw err;
        }
        return null;
      }
    },
    [refreshLibraryState]
  );

  const scheduleCloudPlaylistSync = useCallback(() => {
    if (cloudSyncDebounceRef.current) {
      clearTimeout(cloudSyncDebounceRef.current);
    }
    cloudSyncDebounceRef.current = setTimeout(() => {
      cloudSyncDebounceRef.current = null;
      void syncCloudPlaylistsNow(true);
    }, 3000);
  }, [syncCloudPlaylistsNow]);

  const setDynamicThemeEnabled = useCallback(
    async (enabled: boolean) => {
      setDynamicThemeEnabledState(enabled);
      dynamicThemeEnabledRef.current = enabled;
      await SecureStore.setItemAsync(KEY_DYNAMIC_THEME, enabled ? '1' : '0').catch(() => {});
      if (!enabled) {
        setPalette(DEFAULT_PALETTE);
      } else if (currentTrackRef.current?.artwork_ref) {
        void updateDynamicPalette(currentTrackRef.current.artwork_ref);
      }
    },
    [updateDynamicPalette]
  );

  const loadTrackInternal = useCallback(
    async (
      track: Track,
      newQueue?: Track[],
      explicitIndex?: number,
      forceRematch = false,
      initialSeekMs = 0
    ) => {
      if (isOfflineModeRef.current && !isTrackPlayableOffline(track, offlineUidsRef.current)) {
        notifyOffline(
          `"${track.title}" belum diunduh offline. Hubungkan internet atau pilih lagu bertanda centang hijau.`
        );
        return;
      }

      const gen = ++loadGenRef.current;
      finishedHandledForGenRef.current = -1;
      prefetchedForGenRef.current = -1;
      lyricsFetchedForGenRef.current = -1;
      setErrorMessage(null);
      setCurrentTrack(track);
      currentTrackRef.current = track;
      setIsBuffering(true);
      isBufferingRef.current = true;
      effectiveDurationRef.current = track.duration_ms;
      publishProgress(initialSeekMs, track.duration_ms);
      setLyrics(null);
      setLyricsLoading(false);

      if (newQueue) {
        queueRef.current = newQueue;
        setQueue(newQueue);
        const idx =
          explicitIndex ?? Math.max(0, newQueue.findIndex((t) => t.uid === track.uid));
        queueIndexRef.current = idx;
        setQueueIndex(idx);
      } else if (explicitIndex !== undefined) {
        queueIndexRef.current = explicitIndex;
        setQueueIndex(explicitIndex);
      }

      // Only extract palette immediately when artwork is already a local `file://` URI;
      // otherwise wait for `resolvePlayableTrack` so offline covers (`offline/covers/<uid>.jpg`)
      // are used locally with 0 network bytes instead of fetching an HTTPS thumbnail first.
      const hasLocalArtAlready = Boolean(track.artwork_ref?.startsWith('file://'));
      if (hasLocalArtAlready) {
        void updateDynamicPalette(track.artwork_ref);
      }

      // Non-blocking Spotify oEmbed artwork fetch for CSV/URL imported tracks missing album art
      // (skipped on cellular when Data Saver or Wi-Fi Only background mode is enabled).
      const deferBgOnCellular =
        isMeteredNetworkRef.current &&
        (isCellularSaverActiveRef.current || wifiOnlyBackgroundRef.current);
      if (
        !isOfflineModeRef.current &&
        !deferBgOnCellular &&
        LumeCore.isAvailable() &&
        'Spotify' in track.source &&
        (!track.artwork_ref ||
          (!track.artwork_ref.startsWith('file://') && !track.artwork_ref.includes('ab67616d')))
      ) {
        LumeCore.enrichSpotifyArtwork([track], 1)
          .then((map) => {
            const cover = map[track.uid];
            if (!cover || gen !== loadGenRef.current) return;
            const enriched: Track = { ...track, artwork_ref: cover };
            setCurrentTrack((prev) =>
              prev && prev.uid === track.uid ? { ...prev, artwork_ref: cover } : prev
            );
            currentTrackRef.current = enriched;
            setQueue((prev) =>
              prev.map((q) => (q.uid === track.uid ? { ...q, artwork_ref: cover } : q))
            );
            void updateDynamicPalette(cover);
            const activePlayer = playerRef.current;
            if (activePlayer) {
              const lockScreenArt =
                optimizeArtworkUrl(cover, {
                  targetPx: 256,
                  dataSaver: isCellularSaverActiveRef.current,
                }) || undefined;
              activePlayer.setActiveForLockScreen(
                true,
                {
                  title: enriched.title,
                  artist: trackArtistDisplay(enriched),
                  albumTitle: enriched.album ?? 'Lume Music',
                  artworkUrl: lockScreenArt,
                },
                {
                  showNextTrack: true,
                  showPreviousTrack: true,
                  showSeekForward: false,
                  showSeekBackward: false,
                }
              );
            }
          })
          .catch(() => {});
      }

      if (!LumeCore.isAvailable()) {
        setIsBuffering(false);
        setErrorMessage(
          'Native Rust core belum terpasang. Install .ipa hasil GitHub Actions di iPhone.'
        );
        return;
      }

      try {
        // Guarantee Rust YTM provider uses the effective quality tier before resolving streams
        // (eliminates cold-start & Wi-Fi <-> Cellular transition race conditions).
        const desiredQuality = effectiveAudioQualityRef.current;
        if (appliedAudioQualityRef.current !== desiredQuality) {
          await LumeCore.setAudioQuality(desiredQuality)
            .then(() => {
              appliedAudioQualityRef.current = desiredQuality;
            })
            .catch(() => {});
        }

        let resolved: PlayableStreamDto;
        const cached = !forceRematch ? prefetchCacheRef.current.get(track.uid) : undefined;
        if (cached && cached.expiresAtMs > Date.now()) {
          resolved = cached.stream;
          prefetchCacheRef.current.delete(track.uid);
        } else {
          resolved = await LumeCore.resolvePlayableTrack(track, forceRematch);
        }
        if (gen !== loadGenRef.current) return;

        setCurrentStream(resolved);
        currentStreamRef.current = resolved;

        const effectiveArt = resolved.artwork_uri ?? track.artwork_ref;
        if (resolved.artwork_uri && resolved.artwork_uri !== track.artwork_ref) {
          const updatedTrack: Track = { ...track, artwork_ref: resolved.artwork_uri };
          currentTrackRef.current = updatedTrack;
          setCurrentTrack((prev) =>
            prev && prev.uid === track.uid ? { ...prev, artwork_ref: resolved.artwork_uri! } : prev
          );
          setQueue((prev) =>
            prev.map((q) =>
              q.uid === track.uid ? { ...q, artwork_ref: resolved.artwork_uri! } : q
            )
          );
          void updateDynamicPalette(resolved.artwork_uri);
        } else if (!hasLocalArtAlready) {
          void updateDynamicPalette(effectiveArt);
        }

        const player = playerRef.current;
        if (player) {
          const lockScreenArt =
            optimizeArtworkUrl(effectiveArt, {
              targetPx: 256,
              dataSaver: isCellularSaverActiveRef.current,
            }) || undefined;
          player.replace({ uri: resolved.uri });
          player.setActiveForLockScreen(
            true,
            {
              title: track.title,
              artist: trackArtistDisplay(track),
              albumTitle:
                track.album ?? (resolved.is_offline ? 'Offline Library' : 'Lume Music'),
              artworkUrl: lockScreenArt,
            },
            {
              showNextTrack: true,
              showPreviousTrack: true,
              showSeekForward: false,
              showSeekBackward: false,
            }
          );
          if (initialSeekMs > 1500) {
            await player.seekTo(initialSeekMs / 1000).catch(() => {});
          }
          player.play();
        }
        persistSessionNow();

        // Best-effort history & lyrics fetch without blocking audio start.
        // On cellular with Auto Data Saver ON, always defer lyrics (even for offline/local tracks
        // that might miss SQLite cache or trigger legacy revalidation) until the Lyrics tab is opened.
        LumeCore.recordPlayHistory(track).catch(() => {});
        const shouldEagerFetchLyrics = !isCellularSaverActiveRef.current;
        if (shouldEagerFetchLyrics) {
          lyricsFetchedForGenRef.current = gen;
          setLyricsLoading(true);
          LumeCore.fetchLyrics(track, false)
            .then((data) => {
              if (gen === loadGenRef.current) {
                setLyrics(data);
              }
            })
            .catch(() => {})
            .finally(() => {
              if (gen === loadGenRef.current) {
                setLyricsLoading(false);
              }
            });
        }
      } catch (err) {
        if (gen !== loadGenRef.current) return;
        setIsBuffering(false);
        setIsPlaying(false);
        setErrorMessage(
          sanitizeErrorMessage(err instanceof Error ? err.message : String(err))
        );
      }
    },
    [notifyOffline, persistSessionNow, updateDynamicPalette]
  );

  const cancelSleepTimer = useCallback(() => {
    sleepTimerModeRef.current = 'off';
    sleepTimerEndMsRef.current = null;
    setSleepTimerMode('off');
    setSleepTimerEndMs(null);
  }, []);

  const setSleepTimerMinutes = useCallback((minutes: number) => {
    const endAt = Date.now() + minutes * 60 * 1000;
    sleepTimerModeRef.current = 'minutes';
    sleepTimerEndMsRef.current = endAt;
    setSleepTimerMode('minutes');
    setSleepTimerEndMs(endAt);
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const setSleepTimerEndOfTrack = useCallback(() => {
    sleepTimerModeRef.current = 'end_of_track';
    sleepTimerEndMsRef.current = null;
    setSleepTimerMode('end_of_track');
    setSleepTimerEndMs(null);
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const downgradeSmartToNormal = useCallback(
    (toastMessage?: string) => {
      smartFetchGenRef.current += 1;
      smartFetchingRef.current = false;
      setSmartShuffleLoading(false);
      shuffleModeRef.current = 'normal';
      shuffleRef.current = true;
      setShuffleMode('normal');

      if (smartTrackUidsRef.current.size > 0) {
        const { nextQueue, nextIdx, nextSmartUids } = stripSmartTracksFromQueue(
          queueRef.current,
          queueIndexRef.current,
          smartTrackUidsRef.current,
          true
        );
        queueRef.current = nextQueue;
        queueIndexRef.current = nextIdx;
        smartTrackUidsRef.current = nextSmartUids;
        setQueue(nextQueue);
        setQueueIndex(nextIdx);
        setSmartTrackUids(nextSmartUids);
      }

      if (toastMessage) {
        notifyOffline(toastMessage);
      }
    },
    [notifyOffline]
  );

  const fetchAndInjectSmartTracks = useCallback(
    async (reason: 'activate' | 'topup' | 'new_queue') => {
      if (shuffleModeRef.current !== 'smart' || !LumeCore.isAvailable()) return;
      if (queueRef.current.length === 0) return;

      if (isOfflineModeRef.current) {
        downgradeSmartToNormal(
          'Smart Shuffle butuh koneksi internet — beralih ke Acak biasa.'
        );
        return;
      }

      if (reason === 'topup' && smartFetchingRef.current) return;

      const gen = ++smartFetchGenRef.current;
      smartFetchingRef.current = true;
      setSmartShuffleLoading(true);

      try {
        const curQueue = queueRef.current;
        const curIdx = queueIndexRef.current;
        const active =
          curIdx >= 0 && curIdx < curQueue.length ? curQueue[curIdx] : currentTrackRef.current;
        const seeds = pickSmartSeeds(curQueue, active, smartTrackUidsRef.current, 3);
        if (seeds.length === 0) return;

        const excludes = curQueue.slice(0, 250);
        const recs = await LumeCore.getSmartShuffleRecommendations(seeds, excludes, 12);

        if (gen !== smartFetchGenRef.current || shuffleModeRef.current !== 'smart') return;
        if (isOfflineModeRef.current) {
          downgradeSmartToNormal(
            'Koneksi terputus — Smart Shuffle beralih ke Acak biasa.'
          );
          return;
        }

        if (recs.length > 0) {
          const { nextQueue, nextSmartUids, insertedCount } = interleaveSmartRecommendations(
            queueRef.current,
            queueIndexRef.current,
            smartTrackUidsRef.current,
            recs,
            3
          );
          if (insertedCount > 0) {
            queueRef.current = nextQueue;
            smartTrackUidsRef.current = nextSmartUids;
            setQueue(nextQueue);
            setSmartTrackUids(nextSmartUids);
            persistSessionNow();
          }
        }
      } catch {
        if (gen !== smartFetchGenRef.current || shuffleModeRef.current !== 'smart') return;
        if (reason === 'activate' || isOfflineModeRef.current) {
          downgradeSmartToNormal(
            'Smart Shuffle butuh koneksi internet — beralih ke Acak biasa.'
          );
        }
      } finally {
        if (gen === smartFetchGenRef.current) {
          smartFetchingRef.current = false;
          setSmartShuffleLoading(false);
        }
      }
    },
    [downgradeSmartToNormal, persistSessionNow]
  );

  const advanceTrack = useCallback(
    async (isAutoFinish: boolean) => {
      if (isAutoFinish && sleepTimerModeRef.current === 'end_of_track') {
        playerRef.current?.pause();
        cancelSleepTimer();
        Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
        return;
      }

      const list = queueRef.current;
      if (list.length === 0) return;

      const currentIdx = queueIndexRef.current;
      // Only repeat the same song when it finishes naturally; manual Next always skips ahead.
      if (isAutoFinish && repeatRef.current === 'one' && currentIdx >= 0 && list[currentIdx]) {
        const player = playerRef.current;
        if (player) {
          finishedHandledForGenRef.current = -1;
          await player.seekTo(0);
          publishProgress(0, effectiveDurationRef.current);
          player.play();
          return;
        }
        await loadTrackInternal(list[currentIdx], undefined, currentIdx);
        return;
      }

      const offlineOnly = isOfflineModeRef.current;
      const canPlayTrack = (t: Track | undefined) =>
        Boolean(t && (!offlineOnly || isTrackPlayableOffline(t, offlineUidsRef.current)));

      let nextIdx = -1;
      for (let i = currentIdx + 1; i < list.length; i++) {
        if (canPlayTrack(list[i])) {
          nextIdx = i;
          break;
        }
      }

      if (nextIdx === -1) {
        if (repeatRef.current === 'all' || (!isAutoFinish && list.length > 1)) {
          if (shuffleRef.current && list.length > 1) {
            const basePool = originalQueueRef.current.length > 0 ? originalQueueRef.current : list;
            const playablePool = offlineOnly
              ? basePool.filter((t) => isTrackPlayableOffline(t, offlineUidsRef.current))
              : basePool;
            if (playablePool.length === 0) {
              playerRef.current?.pause();
              if (offlineOnly) {
                notifyOffline('Tidak ada lagu offline lain di antrean.');
              }
              return;
            }
            const reshuffled = fisherYatesShuffle(playablePool);
            // Avoid immediately repeating the exact song that just finished.
            if (reshuffled.length > 1 && reshuffled[0].uid === list[currentIdx]?.uid) {
              [reshuffled[0], reshuffled[1]] = [reshuffled[1], reshuffled[0]];
            }
            smartTrackUidsRef.current = new Set();
            setSmartTrackUids(new Set());
            await loadTrackInternal(reshuffled[0], reshuffled, 0);
            if (shuffleModeRef.current === 'smart' && !offlineOnly) {
              void fetchAndInjectSmartTracks('new_queue');
            }
            return;
          }
          for (let i = 0; i <= Math.min(currentIdx, list.length - 1); i++) {
            if (canPlayTrack(list[i]) && (i !== currentIdx || repeatRef.current === 'all')) {
              nextIdx = i;
              break;
            }
          }
        }
      }

      if (nextIdx === -1) {
        playerRef.current?.pause();
        if (offlineOnly) {
          notifyOffline('Tidak ada lagu offline lain di antrean.');
        }
        return;
      }

      await loadTrackInternal(list[nextIdx], undefined, nextIdx);

      if (
        shuffleModeRef.current === 'smart' &&
        !offlineOnly &&
        countUpcomingSmartTracks(queueRef.current, nextIdx, smartTrackUidsRef.current, 15) < 2
      ) {
        void fetchAndInjectSmartTracks('topup');
      }
    },
    [cancelSleepTimer, fetchAndInjectSmartTracks, loadTrackInternal, notifyOffline]
  );

  const nextTrack = useCallback(async () => {
    await advanceTrack(false);
  }, [advanceTrack]);

  const previousTrack = useCallback(async () => {
    const list = queueRef.current;
    if (list.length === 0) return;

    if (progressStore.snapshot.positionMs > 3000 && playerRef.current) {
      await playerRef.current.seekTo(0);
      publishProgress(0, effectiveDurationRef.current);
      return;
    }

    const currentIdx = queueIndexRef.current;
    const offlineOnly = isOfflineModeRef.current;
    const canPlayTrack = (t: Track | undefined) =>
      Boolean(t && (!offlineOnly || isTrackPlayableOffline(t, offlineUidsRef.current)));

    let prevIdx = -1;
    for (let offset = 1; offset <= list.length; offset++) {
      const candidate = (currentIdx - offset + list.length) % list.length;
      if (canPlayTrack(list[candidate])) {
        prevIdx = candidate;
        break;
      }
    }

    if (prevIdx === -1) {
      if (offlineOnly) {
        notifyOffline('Tidak ada lagu offline sebelumnya di antrean.');
      }
      return;
    }

    await loadTrackInternal(list[prevIdx], undefined, prevIdx);
  }, [loadTrackInternal, notifyOffline]);

  // Initialize native iOS AVAudioSession + persistent AudioPlayer + Lock Screen Remote Commands.
  useEffect(() => {
    let mounted = true;

    SecureStore.getItemAsync(KEY_DYNAMIC_THEME)
      .then((val) => {
        if (val === '0') {
          setDynamicThemeEnabledState(false);
          dynamicThemeEnabledRef.current = false;
        }
      })
      .catch(() => {});

    SecureStore.getItemAsync(KEY_MANUAL_OFFLINE)
      .then((val) => {
        if (mounted && val === '1') {
          setManualOfflineModeState(true);
          isOfflineModeRef.current = true;
        }
      })
      .catch(() => {});

    SecureStore.getItemAsync(KEY_AUDIO_QUALITY)
      .then((val) => {
        if (!mounted) return;
        const parsed: AudioQuality =
          val === 'low' || val === 'high' || val === 'standard' ? val : 'standard';
        setAudioQualityState(parsed);
      })
      .catch(() => {});

    SecureStore.getItemAsync(KEY_AUTO_CELLULAR_SAVER)
      .then((val) => {
        if (mounted && val === '0') {
          setAutoCellularDataSaverState(false);
        }
      })
      .catch(() => {});

    SecureStore.getItemAsync(KEY_WIFI_ONLY_BG)
      .then((val) => {
        if (mounted && val === '0') {
          setWifiOnlyBackgroundState(false);
          wifiOnlyBackgroundRef.current = false;
        }
      })
      .catch(() => {});

    const unsubNetwork = LumeCore.subscribeNetworkStatus((status) => {
      if (!mounted) return;
      const offline = Boolean(status.isOffline);
      const nextConn = status.connectionType ?? 'unknown';
      const nextMetered = Boolean(
        nextConn === 'cellular' || status.isExpensive || status.isConstrained
      );
      connectionTypeRef.current = nextConn;
      isMeteredNetworkRef.current = nextMetered;
      setIsDeviceOffline(offline);
      setConnectionType(nextConn);
      setIsMeteredNetwork(nextMetered);
    });

    setAudioModeAsync({
      playsInSilentMode: true,
      shouldPlayInBackground: true,
      interruptionMode: 'doNotMix',
      allowsRecording: false,
      shouldRouteThroughEarpiece: false,
    }).catch(() => {});

    const player = createAudioPlayer(null, {
      updateInterval: 50,
      keepAudioSessionActive: true,
      preferredForwardBufferDuration: 15,
      allowsExternalPlayback: false,
    });
    playerRef.current = player;

    const statusSub = player.addListener('playbackStatusUpdate', (status) => {
      if (!mounted) return;
      if (isPlayingRef.current !== status.playing) {
        isPlayingRef.current = status.playing;
        setIsPlaying(status.playing);
      }
      if (isBufferingRef.current !== status.isBuffering) {
        isBufferingRef.current = status.isBuffering;
        setIsBuffering(status.isBuffering);
      }

      const reportedPosMs = Math.round((status.currentTime || 0) * 1000);
      const trackMetaDurationMs = currentTrackRef.current?.duration_ms ?? 0;
      const reportedDurMs =
        status.duration && Number.isFinite(status.duration) && status.duration > 0
          ? Math.round(status.duration * 1000)
          : 0;

      // Guard against Apple AVPlayer's known 2x duration inflation on YouTube DASH M4A streams
      // (e.g. 4:03 reported as 8:03 with 4 minutes of trailing silence).
      let effectiveDur = trackMetaDurationMs;
      if (reportedDurMs > 0) {
        if (trackMetaDurationMs <= 0) {
          effectiveDur = reportedDurMs;
        } else if (reportedDurMs <= trackMetaDurationMs * 1.22) {
          effectiveDur = reportedDurMs;
        } else {
          effectiveDur = trackMetaDurationMs;
        }
      }

      if (effectiveDur > 0) {
        effectiveDurationRef.current = effectiveDur;
      }

      const clampedPos =
        effectiveDur > 0 ? Math.min(reportedPosMs, effectiveDur) : reportedPosMs;
      publishProgress(clampedPos, effectiveDurationRef.current);

      // Deferred next-track stream prefetch (matching Desktop's zero-delay Next track).
      // Skipped automatically on cellular when Auto Data Saver is active to save InnerTube JSON traffic.
      const prefetchThreshold =
        effectiveDur > 0 ? Math.min(PREFETCH_MIN_PLAYED_MS, effectiveDur * 0.25) : PREFETCH_MIN_PLAYED_MS;
      if (
        !isOfflineModeRef.current &&
        !isCellularSaverActiveRef.current &&
        status.playing &&
        clampedPos >= prefetchThreshold &&
        prefetchedForGenRef.current !== loadGenRef.current &&
        LumeCore.isAvailable()
      ) {
        prefetchedForGenRef.current = loadGenRef.current;
        const list = queueRef.current;
        const curIdx = queueIndexRef.current;
        const nextIdx =
          curIdx + 1 < list.length
            ? curIdx + 1
            : repeatRef.current === 'all' && list.length > 1
              ? 0
              : -1;
        const nextCandidate = nextIdx >= 0 ? list[nextIdx] : undefined;
        if (nextCandidate && nextCandidate.uid !== currentTrackRef.current?.uid) {
          const existing = prefetchCacheRef.current.get(nextCandidate.uid);
          if (!existing || existing.expiresAtMs <= Date.now()) {
            LumeCore.resolvePlayableTrack(nextCandidate, false)
              .then((stream) => {
                if (prefetchCacheRef.current.size >= 8) {
                  const firstKey = prefetchCacheRef.current.keys().next().value;
                  if (firstKey) prefetchCacheRef.current.delete(firstKey);
                }
                prefetchCacheRef.current.set(nextCandidate.uid, {
                  stream,
                  expiresAtMs: Date.now() + PREFETCH_TTL_MS,
                });
              })
              .catch(() => {});
          }
        }
      }

      if (status.error) {
        setErrorMessage(status.error);
      }

      const hitInflatedEnd =
        effectiveDur > 0 &&
        reportedDurMs > effectiveDur * 1.22 &&
        reportedPosMs >= effectiveDur - 350 &&
        status.playing;

      if (
        (status.didJustFinish || hitInflatedEnd) &&
        finishedHandledForGenRef.current !== loadGenRef.current
      ) {
        finishedHandledForGenRef.current = loadGenRef.current;
        if (hitInflatedEnd) {
          player.pause();
        }
        void advanceTrack(true);
      }
    });

    const unsubRemote = LumeCore.subscribeRemoteCommands(
      () => {
        void nextTrack();
      },
      () => {
        void previousTrack();
      }
    );

    void refreshOfflineCache();
    void refreshLibraryState();

    // Gently backfill missing on-disk covers for previously downloaded offline songs when online
    // (automatically deferred on cellular when Wi-Fi Only background mode is enabled).
    const backfillTimer = setTimeout(() => {
      if (mounted && !isOfflineModeRef.current && missingOfflineCoverCountRef.current > 0) {
        void backfillOfflineCoversNow(true);
      }
    }, 1500);

    // Restore last playback session (queue, track, position, shuffle, repeat) on cold launch.
    void (async () => {
      try {
        const file = getSessionFile();
        if (file.exists) {
          const raw = await file.text();
          const saved = JSON.parse(raw) as Partial<PersistedSession>;
          if (mounted && saved && Array.isArray(saved.queue) && saved.currentTrack) {
            const restoredQueue = saved.queue;
            const restoredOrig =
              Array.isArray(saved.originalQueue) && saved.originalQueue.length > 0
                ? saved.originalQueue
                : restoredQueue;
            const idx =
              typeof saved.queueIndex === 'number' &&
              saved.queueIndex >= 0 &&
              saved.queueIndex < restoredQueue.length
                ? saved.queueIndex
                : Math.max(0, restoredQueue.findIndex((t) => t.uid === saved.currentTrack?.uid));
            queueRef.current = restoredQueue;
            originalQueueRef.current = restoredOrig;
            queueIndexRef.current = idx;
            currentTrackRef.current = saved.currentTrack;
            const restoredShuffleMode: ShuffleMode =
              saved.shuffleMode === 'smart' ||
              saved.shuffleMode === 'normal' ||
              saved.shuffleMode === 'off'
                ? saved.shuffleMode
                : saved.shuffle
                  ? 'normal'
                  : 'off';
            const restoredSmartUids = new Set<string>(
              Array.isArray(saved.smartTrackUids) ? saved.smartTrackUids : []
            );
            shuffleModeRef.current = restoredShuffleMode;
            shuffleRef.current = restoredShuffleMode !== 'off';
            smartTrackUidsRef.current = restoredSmartUids;
            repeatRef.current =
              saved.repeat === 'off' || saved.repeat === 'one' || saved.repeat === 'all'
                ? saved.repeat
                : 'all';
            effectiveDurationRef.current = saved.currentTrack.duration_ms;

            setQueue(restoredQueue);
            setQueueIndex(idx);
            setCurrentTrack(saved.currentTrack);
            setShuffleMode(restoredShuffleMode);
            setSmartTrackUids(restoredSmartUids);
            setRepeat(repeatRef.current);
            publishProgress(
              Math.max(0, Math.min(saved.positionMs ?? 0, saved.currentTrack.duration_ms)),
              saved.currentTrack.duration_ms
            );
            void updateDynamicPalette(saved.currentTrack.artwork_ref);
          }
        }
      } catch {
        // Ignore corrupt/missing session file.
      } finally {
        sessionRestoredRef.current = true;
      }
    })();

    const appStateSub = AppState.addEventListener('change', (state) => {
      if (state === 'background' || state === 'inactive') {
        persistSessionNow();
      } else if (state === 'active' && !isOfflineModeRef.current) {
        void syncCloudPlaylistsNow(true);
        if (missingOfflineCoverCountRef.current > 0) {
          void backfillOfflineCoversNow(true);
        }
      }
    });

    const initialSyncTimer = setTimeout(() => {
      if (mounted && !isOfflineModeRef.current) {
        void syncCloudPlaylistsNow(true);
      }
    }, 1500);

    return () => {
      mounted = false;
      clearTimeout(backfillTimer);
      clearTimeout(initialSyncTimer);
      if (cloudSyncDebounceRef.current) {
        clearTimeout(cloudSyncDebounceRef.current);
      }
      if (offlineNoticeTimerRef.current) {
        clearTimeout(offlineNoticeTimerRef.current);
      }
      unsubNetwork();
      appStateSub.remove();
      statusSub.remove();
      unsubRemote();
      player.clearLockScreenControls();
      player.remove();
      playerRef.current = null;
    };
  }, [
    advanceTrack,
    backfillOfflineCoversNow,
    nextTrack,
    persistSessionNow,
    previousTrack,
    refreshLibraryState,
    refreshOfflineCache,
    syncCloudPlaylistsNow,
    updateDynamicPalette,
  ]);

  // Keep isolated cellular-saver store & Rust YTM audio quality in sync with Wi-Fi <-> Cellular state.
  useEffect(() => {
    publishCellularSaver(isCellularSaverActive);
    prefetchCacheRef.current.clear();
    if (LumeCore.isAvailable() && appliedAudioQualityRef.current !== effectiveAudioQuality) {
      void LumeCore.setAudioQuality(effectiveAudioQuality)
        .then(() => {
          appliedAudioQualityRef.current = effectiveAudioQuality;
        })
        .catch(() => {});
    }
  }, [effectiveAudioQuality, isCellularSaverActive]);

  // Auto-backfill missing offline covers & dismiss offline notice as soon as connectivity returns;
  // automatically downgrade Smart Shuffle to normal Shuffle when connectivity drops.
  useEffect(() => {
    if (!isOfflineMode) {
      offlineSmartWarnedRef.current = false;
      clearOfflineNotice();
      void syncCloudPlaylistsNow(true);
      if (missingOfflineCoverCountRef.current > 0) {
        void backfillOfflineCoversNow(true);
      }
    } else if (shuffleModeRef.current === 'smart') {
      downgradeSmartToNormal('Koneksi terputus — Smart Shuffle beralih ke Acak biasa.');
    }
  }, [
    backfillOfflineCoversNow,
    clearOfflineNotice,
    connectionType,
    downgradeSmartToNormal,
    isOfflineMode,
  ]);

  // Countdown tick for Sleep Timer (only runs when minutes timer is active).
  useEffect(() => {
    if (sleepTimerMode !== 'minutes' || !sleepTimerEndMs) return;
    const id = setInterval(() => {
      if (sleepTimerEndMsRef.current && Date.now() >= sleepTimerEndMsRef.current) {
        playerRef.current?.pause();
        cancelSleepTimer();
        Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
    }, 1000);
    return () => clearInterval(id);
  }, [cancelSleepTimer, sleepTimerEndMs, sleepTimerMode]);

  const playTrack = useCallback(
    async (
      track: Track,
      newQueue?: Track[],
      forceRematch = false,
      overrideShuffle?: boolean
    ) => {
      if (isOfflineModeRef.current && !isTrackPlayableOffline(track, offlineUidsRef.current)) {
        notifyOffline(
          `"${track.title}" belum diunduh offline. Hubungkan internet atau pilih lagu bertanda centang hijau.`
        );
        return;
      }

      const nextShuffleMode: ShuffleMode =
        overrideShuffle === undefined
          ? shuffleModeRef.current
          : overrideShuffle
            ? shuffleModeRef.current === 'smart' && !isOfflineModeRef.current
              ? 'smart'
              : 'normal'
            : 'off';

      if (nextShuffleMode !== shuffleModeRef.current) {
        shuffleModeRef.current = nextShuffleMode;
        shuffleRef.current = nextShuffleMode !== 'off';
        setShuffleMode(nextShuffleMode);
      }

      smartFetchGenRef.current += 1;
      smartFetchingRef.current = false;
      setSmartShuffleLoading(false);
      smartTrackUidsRef.current = new Set();
      setSmartTrackUids(new Set());

      const sourceList = newQueue && newQueue.length > 0 ? [...newQueue] : [track];
      originalQueueRef.current = sourceList;

      if (nextShuffleMode !== 'off' && sourceList.length > 1) {
        const rest = sourceList.filter((t) => t.uid !== track.uid);
        const shuffledQueue = [track, ...fisherYatesShuffle(rest)];
        await loadTrackInternal(track, shuffledQueue, 0, forceRematch);
      } else {
        const idx = Math.max(0, sourceList.findIndex((t) => t.uid === track.uid));
        await loadTrackInternal(track, sourceList, idx, forceRematch);
      }

      if (nextShuffleMode === 'smart') {
        if (isOfflineModeRef.current) {
          downgradeSmartToNormal(
            'Smart Shuffle butuh koneksi internet — beralih ke Acak biasa.'
          );
        } else {
          void fetchAndInjectSmartTracks('new_queue');
        }
      }
    },
    [downgradeSmartToNormal, fetchAndInjectSmartTracks, loadTrackInternal, notifyOffline]
  );

  const playNext = useCallback(
    (track: Track) => {
      if (isOfflineModeRef.current && !isTrackPlayableOffline(track, offlineUidsRef.current)) {
        notifyOffline(`"${track.title}" belum diunduh offline sehingga tidak bisa ditambahkan saat offline.`);
        return;
      }
      setQueue((prev) => {
        const next = prev.length === 0 ? [track] : [...prev];
        if (prev.length > 0) {
          const idx = Math.max(0, queueIndexRef.current);
          next.splice(idx + 1, 0, track);
        }
        queueRef.current = next;
        return next;
      });
      Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
    },
    [notifyOffline]
  );

  const addToQueue = useCallback(
    (track: Track) => {
      if (isOfflineModeRef.current && !isTrackPlayableOffline(track, offlineUidsRef.current)) {
        notifyOffline(`"${track.title}" belum diunduh offline sehingga tidak bisa ditambahkan saat offline.`);
        return;
      }
      setQueue((prev) => {
        const next = [...prev, track];
        queueRef.current = next;
        return next;
      });
      Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
    },
    [notifyOffline]
  );

  const removeFromQueue = useCallback((index: number) => {
    setQueue((prev) => {
      if (index < 0 || index >= prev.length || index === queueIndexRef.current) return prev;
      const next = prev.filter((_, i) => i !== index);
      queueRef.current = next;
      if (index < queueIndexRef.current) {
        const nextIdx = Math.max(0, queueIndexRef.current - 1);
        queueIndexRef.current = nextIdx;
        setQueueIndex(nextIdx);
      }
      return next;
    });
  }, []);

  const reorderQueue = useCallback((fromIndex: number, toIndex: number) => {
    const prev = queueRef.current;
    if (
      fromIndex === toIndex ||
      fromIndex < 0 ||
      toIndex < 0 ||
      fromIndex >= prev.length ||
      toIndex >= prev.length
    ) {
      return;
    }
    const next = [...prev];
    const [moved] = next.splice(fromIndex, 1);
    next.splice(toIndex, 0, moved);

    let nextActiveIdx = queueIndexRef.current;
    if (fromIndex === nextActiveIdx) {
      nextActiveIdx = toIndex;
    } else if (fromIndex < nextActiveIdx && toIndex >= nextActiveIdx) {
      nextActiveIdx -= 1;
    } else if (fromIndex > nextActiveIdx && toIndex <= nextActiveIdx) {
      nextActiveIdx += 1;
    }

    queueRef.current = next;
    queueIndexRef.current = nextActiveIdx;
    setQueue(next);
    setQueueIndex(nextActiveIdx);
    if (!shuffleRef.current) {
      originalQueueRef.current = next;
    }
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const jumpToQueueIndex = useCallback(
    async (index: number) => {
      const list = queueRef.current;
      if (index < 0 || index >= list.length) return;
      const target = list[index];
      if (isOfflineModeRef.current && !isTrackPlayableOffline(target, offlineUidsRef.current)) {
        notifyOffline(`"${target.title}" belum diunduh offline.`);
        return;
      }
      await loadTrackInternal(target, undefined, index);
      if (
        shuffleModeRef.current === 'smart' &&
        !isOfflineModeRef.current &&
        countUpcomingSmartTracks(queueRef.current, index, smartTrackUidsRef.current, 15) < 2
      ) {
        void fetchAndInjectSmartTracks('topup');
      }
    },
    [fetchAndInjectSmartTracks, loadTrackInternal, notifyOffline]
  );

  const clearUpcomingQueue = useCallback(() => {
    setQueue((prev) => {
      const idx = queueIndexRef.current;
      const next = idx < 0 || idx >= prev.length ? [] : prev.slice(0, idx + 1);
      queueRef.current = next;
      return next;
    });
  }, []);

  const togglePlayPause = useCallback(() => {
    const player = playerRef.current;
    const active = currentTrackRef.current;
    if (!player || !active) return;
    if (player.playing) {
      player.pause();
      persistSessionNow();
    } else if (!currentStreamRef.current) {
      if (isOfflineModeRef.current && !isTrackPlayableOffline(active, offlineUidsRef.current)) {
        notifyOffline(`"${active.title}" belum diunduh offline. Pilih lagu di tab Offline.`);
        return;
      }
      // Cold-restored session: load stream and seek straight to saved position!
      void loadTrackInternal(
        active,
        undefined,
        queueIndexRef.current >= 0 ? queueIndexRef.current : undefined,
        false,
        progressStore.snapshot.positionMs
      );
    } else {
      player.play();
    }
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, [loadTrackInternal, notifyOffline, persistSessionNow]);

  const seekToMs = useCallback(async (ms: number) => {
    const player = playerRef.current;
    if (!player) return;
    const maxMs = effectiveDurationRef.current > 0 ? effectiveDurationRef.current - 400 : ms;
    const clampedMs = Math.max(0, Math.min(ms, Math.max(0, maxMs)));
    await player.seekTo(clampedMs / 1000);
    publishProgress(Math.round(clampedMs), effectiveDurationRef.current);
  }, []);

  const toggleShuffle = useCallback(() => {
    const curMode = shuffleModeRef.current;
    const curQueue = queueRef.current;
    const curIdx = queueIndexRef.current;
    const active =
      curIdx >= 0 && curIdx < curQueue.length ? curQueue[curIdx] : currentTrackRef.current;

    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});

    // Cycle: off -> normal -> smart -> off (with graceful offline fallback).
    if (curMode === 'off') {
      offlineSmartWarnedRef.current = false;
      shuffleModeRef.current = 'normal';
      shuffleRef.current = true;
      setShuffleMode('normal');

      if (curQueue.length > 1) {
        if (originalQueueRef.current.length === 0) {
          originalQueueRef.current = [...curQueue];
        }
        if (active) {
          const rest = curQueue.filter((t, i) => i !== curIdx && t.uid !== active.uid);
          const shuffled = [active, ...fisherYatesShuffle(rest)];
          queueRef.current = shuffled;
          queueIndexRef.current = 0;
          setQueue(shuffled);
          setQueueIndex(0);
        } else {
          const shuffled = fisherYatesShuffle(curQueue);
          queueRef.current = shuffled;
          queueIndexRef.current = 0;
          setQueue(shuffled);
          setQueueIndex(0);
        }
      }
      persistSessionNow();
      return;
    }

    if (curMode === 'normal') {
      if (isOfflineModeRef.current) {
        if (!offlineSmartWarnedRef.current) {
          offlineSmartWarnedRef.current = true;
          notifyOffline(
            'Smart Shuffle butuh koneksi internet — menggunakan Acak biasa. Ketuk lagi untuk matikan Acak.'
          );
          return;
        }
        // Second tap while offline cleanly turns Shuffle off so user is never trapped.
        offlineSmartWarnedRef.current = false;
      } else {
        shuffleModeRef.current = 'smart';
        shuffleRef.current = true;
        setShuffleMode('smart');
        if (originalQueueRef.current.length === 0 && curQueue.length > 0) {
          originalQueueRef.current = curQueue.filter((t) => !smartTrackUidsRef.current.has(t.uid));
        }
        persistSessionNow();
        void fetchAndInjectSmartTracks('activate');
        return;
      }
    }

    // Leaving 'smart' (or 'normal' on second offline tap) -> 'off'
    smartFetchGenRef.current += 1;
    smartFetchingRef.current = false;
    setSmartShuffleLoading(false);
    shuffleModeRef.current = 'off';
    shuffleRef.current = false;
    setShuffleMode('off');

    const activeWasSmart = Boolean(active && smartTrackUidsRef.current.has(active.uid));
    const nextSmartUids = activeWasSmart && active ? new Set([active.uid]) : new Set<string>();
    smartTrackUidsRef.current = nextSmartUids;
    setSmartTrackUids(nextSmartUids);

    if (originalQueueRef.current.length > 0) {
      const restoredOrig = [...originalQueueRef.current];
      if (activeWasSmart && active) {
        const restored = [active, ...restoredOrig.filter((t) => t.uid !== active.uid)];
        queueRef.current = restored;
        queueIndexRef.current = 0;
        setQueue(restored);
        setQueueIndex(0);
      } else {
        const restoredIdx = active
          ? Math.max(0, restoredOrig.findIndex((t) => t.uid === active.uid))
          : 0;
        queueRef.current = restoredOrig;
        queueIndexRef.current = restoredIdx;
        setQueue(restoredOrig);
        setQueueIndex(restoredIdx);
      }
    } else if (curQueue.length > 0) {
      const { nextQueue, nextIdx } = stripSmartTracksFromQueue(
        curQueue,
        curIdx,
        smartTrackUidsRef.current,
        true
      );
      queueRef.current = nextQueue;
      queueIndexRef.current = nextIdx;
      setQueue(nextQueue);
      setQueueIndex(nextIdx);
    }
    persistSessionNow();
  }, [fetchAndInjectSmartTracks, notifyOffline, persistSessionNow]);

  const cycleRepeat = useCallback(() => {
    const cur = repeatRef.current;
    const next: RepeatMode = cur === 'off' ? 'all' : cur === 'all' ? 'one' : 'off';
    repeatRef.current = next;
    setRepeat(next);
    Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }, []);

  const toggleLikeTrack = useCallback(
    async (track: Track): Promise<boolean> => {
      const currentlyLiked = likedUids.has(track.uid);
      const nextLiked = !currentlyLiked;
      await LumeCore.setTrackLiked(track, nextLiked);
      setCurrentTrack((prev) =>
        prev && prev.uid === track.uid ? { ...prev, is_liked: nextLiked } : prev
      );
      setQueue((prev) =>
        prev.map((t) => (t.uid === track.uid ? { ...t, is_liked: nextLiked } : t))
      );
      await refreshLibraryState();
      Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
      return nextLiked;
    },
    [likedUids, refreshLibraryState]
  );

  const toggleLikeCurrent = useCallback(async () => {
    if (!currentTrack) return;
    await toggleLikeTrack(currentTrack);
  }, [currentTrack, toggleLikeTrack]);

  const downloadOffline = useCallback(
    async (track: Track) => {
      if (downloadingUids.has(track.uid) || offlineUids.has(track.uid)) return;
      if (isOfflineModeRef.current) {
        notifyOffline('Hubungkan internet untuk mengunduh lagu ke penyimpanan offline.');
        return;
      }
      setDownloadingUids((prev) => new Set(prev).add(track.uid));
      try {
        await LumeCore.downloadTrackOffline(track);
        await refreshOfflineCache();
        Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      } catch (err) {
        setErrorMessage(
          sanitizeErrorMessage(err instanceof Error ? err.message : String(err))
        );
      } finally {
        setDownloadingUids((prev) => {
          const next = new Set(prev);
          next.delete(track.uid);
          return next;
        });
      }
    },
    [downloadingUids, notifyOffline, offlineUids, refreshOfflineCache]
  );

  const cancelBatchDownload = useCallback(() => {
    batchCancelRef.current = true;
    setBatchDownload((prev) =>
      prev ? { ...prev, statusNote: 'Membatalkan setelah lagu ini...' } : null
    );
  }, []);

  /**
   * Rate-limit-safe sequential playlist downloader:
   * - Concurrency = 1 (never floods InnerTube / Spotify / LRCLIB)
   * - Instant skip for already-cached tracks (supports resume!)
   * - Polite pacing with jitter: 1.2–1.7s for YTM tracks, 2.2–2.9s for Spotify->YTM matches
   * - Exponential backoff on 429/403/network errors; auto-stops after 3 consecutive failures
   */
  const downloadPlaylistOffline = useCallback(
    async (playlistName: string, tracks: Track[]) => {
      if (tracks.length === 0) return;
      if (isOfflineModeRef.current) {
        notifyOffline('Hubungkan internet untuk mengunduh playlist ke penyimpanan offline.');
        return;
      }
      if (batchRunningRef.current) {
        setErrorMessage('Masih ada unduhan playlist yang berjalan. Batalkan dulu jika ingin ganti.');
        return;
      }

      batchRunningRef.current = true;
      batchCancelRef.current = false;

      // Fresh snapshot of already-downloaded UIDs so resume always skips completed tracks.
      let alreadyOffline = new Set<string>(offlineUids);
      try {
        const fresh = await LumeCore.listOfflineTracks();
        alreadyOffline = new Set(fresh.map((e) => e.track.uid));
      } catch {
        // Use in-memory set.
      }

      let completed = 0;
      let skipped = 0;
      let failed = 0;
      let consecutiveErrors = 0;

      setBatchDownload({
        playlistName,
        total: tracks.length,
        completed: 0,
        skipped: 0,
        failed: 0,
        currentTitle: 'Menyiapkan antrean aman...',
        active: true,
        statusNote: 'Mode aman rate-limit (1 lagu/giliran)',
      });

      try {
        for (const track of tracks) {
          if (batchCancelRef.current) break;
          if (isOfflineModeRef.current) {
            notifyOffline(`Koneksi terputus — unduhan dijeda (${completed}/${tracks.length} tersimpan).`);
            break;
          }

          if ('Local' in track.source || alreadyOffline.has(track.uid)) {
            skipped += 1;
            completed += 1;
            setBatchDownload((prev) =>
              prev ? { ...prev, completed, skipped, currentTitle: track.title } : null
            );
            continue;
          }

          setBatchDownload((prev) =>
            prev
              ? {
                  ...prev,
                  currentTitle: track.title,
                  statusNote: 'Mengunduh chunk 512 KB...',
                }
              : null
          );
          setDownloadingUids((prev) => new Set(prev).add(track.uid));

          let downloadedThisTrack = false;
          for (let attempt = 0; attempt < 2; attempt++) {
            if (batchCancelRef.current) break;
            try {
              await LumeCore.downloadTrackOffline(track);
              alreadyOffline.add(track.uid);
              downloadedThisTrack = true;
              consecutiveErrors = 0;
              break;
            } catch (err) {
              const msg = err instanceof Error ? err.message : String(err);
              const isRateLimit = msg.includes('429') || msg.includes('403');
              if (attempt === 0) {
                const backoffMs = isRateLimit ? 8000 : 3500;
                setBatchDownload((prev) =>
                  prev
                    ? {
                        ...prev,
                        statusNote: isRateLimit
                          ? 'Menunggu jeda rate-limit (8 dtk)...'
                          : 'Koneksi goyang, coba ulang (3.5 dtk)...',
                      }
                    : null
                );
                await sleepMs(backoffMs);
              }
            }
          }

          setDownloadingUids((prev) => {
            const next = new Set(prev);
            next.delete(track.uid);
            return next;
          });

          if (downloadedThisTrack) {
            completed += 1;
            await refreshOfflineCache();
          } else if (!batchCancelRef.current) {
            failed += 1;
            consecutiveErrors += 1;
          }

          setBatchDownload((prev) =>
            prev ? { ...prev, completed, skipped, failed } : null
          );

          if (consecutiveErrors >= 3) {
            setErrorMessage(
              `Unduhan dijeda otomatis setelah 3 gagal berturut-turut untuk menjaga rate-limit API (${completed}/${tracks.length} selesai). Tekan Offline All lagi nanti untuk lanjut.`
            );
            break;
          }

          if (!batchCancelRef.current && completed + failed < tracks.length) {
            const isSpotify = 'Spotify' in track.source;
            const baseDelay = isSpotify ? 2200 : 1200;
            const jitter = Math.floor(Math.random() * (isSpotify ? 700 : 500));
            setBatchDownload((prev) =>
              prev ? { ...prev, statusNote: 'Jeda aman rate-limit...' } : null
            );
            await sleepMs(baseDelay + jitter);
          }
        }
      } finally {
        batchRunningRef.current = false;
        const wasCancelled = batchCancelRef.current;
        setBatchDownload({
          playlistName,
          total: tracks.length,
          completed,
          skipped,
          failed,
          currentTitle: wasCancelled
            ? `Dibatalkan (${completed}/${tracks.length} tersimpan)`
            : `Selesai (${completed}/${tracks.length} siap offline)`,
          active: false,
          statusNote:
            failed > 0
              ? `${failed} gagal — tekan Offline All lagi untuk lanjutkan yang tersisa`
              : null,
        });
        if (!wasCancelled && failed === 0) {
          Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
        }
        setTimeout(() => {
          setBatchDownload((cur) => (cur && !cur.active ? null : cur));
        }, 5000);
      }
    },
    [notifyOffline, offlineUids, refreshOfflineCache]
  );

  const removeOffline = useCallback(
    async (trackUid: string) => {
      await LumeCore.deleteOfflineTrack(trackUid);
      await refreshOfflineCache();
    },
    [refreshOfflineCache]
  );

  const clearAllOffline = useCallback(async () => {
    await LumeCore.clearAllOfflineTracks();
    await refreshOfflineCache();
  }, [refreshOfflineCache]);

  const ensureLyricsLoaded = useCallback(() => {
    const track = currentTrackRef.current;
    const gen = loadGenRef.current;
    if (!track || !LumeCore.isAvailable() || lyricsFetchedForGenRef.current === gen) {
      return;
    }
    lyricsFetchedForGenRef.current = gen;
    setLyricsLoading(true);
    LumeCore.fetchLyrics(track, false)
      .then((data) => {
        if (gen === loadGenRef.current) {
          setLyrics(data);
        }
      })
      .catch(() => {})
      .finally(() => {
        if (gen === loadGenRef.current) {
          setLyricsLoading(false);
        }
      });
  }, []);

  const refreshLyrics = useCallback(async () => {
    const track = currentTrackRef.current;
    if (!track || !LumeCore.isAvailable()) return;
    if (isOfflineModeRef.current) {
      notifyOffline('Memuat ulang lirik membutuhkan koneksi internet.');
      return;
    }
    const gen = loadGenRef.current;
    lyricsFetchedForGenRef.current = gen;
    setLyricsLoading(true);
    try {
      const data = await LumeCore.fetchLyrics(track, true);
      if (gen === loadGenRef.current) {
        setLyrics(data);
      }
    } catch {
      // Ignore refresh failure.
    } finally {
      if (gen === loadGenRef.current) {
        setLyricsLoading(false);
      }
    }
  }, [notifyOffline]);

  const openTrackMenu = useCallback((track: Track, context?: TrackMenuContext) => {
    setMenuTrack(track);
    setMenuTrackContext(context ?? null);
  }, []);
  const closeTrackMenu = useCallback(() => {
    setMenuTrack(null);
    setMenuTrackContext(null);
  }, []);
  const clearError = useCallback(() => setErrorMessage(null), []);

  const value = useMemo<PlayerContextValue>(
    () => ({
      currentTrack,
      currentStream,
      queue,
      queueIndex,
      isPlaying,
      isBuffering,
      isDeviceOffline,
      manualOfflineMode,
      isOfflineMode,
      connectionType,
      offlineNotice,
      shuffle,
      shuffleMode,
      smartTrackUids,
      smartShuffleLoading,
      repeat,
      sleepTimerMode,
      sleepTimerEndMs,
      lyrics,
      lyricsLoading,
      likedTracks,
      likedUids,
      playlists,
      playlistOfflineCounts,
      offlineUids,
      downloadingUids,
      offlineEntries,
      offlineBytes,
      missingOfflineCoverCount,
      backfillingCovers,
      batchDownload,
      palette,
      dynamicThemeEnabled,
      audioQuality,
      effectiveAudioQuality,
      autoCellularDataSaver,
      isCellularSaverActive,
      wifiOnlyBackground,
      menuTrack,
      menuTrackContext,
      errorMessage,
      playTrack,
      playNext,
      addToQueue,
      removeFromQueue,
      reorderQueue,
      jumpToQueueIndex,
      clearUpcomingQueue,
      togglePlayPause,
      nextTrack,
      previousTrack,
      seekToMs,
      toggleShuffle,
      cycleRepeat,
      setSleepTimerMinutes,
      setSleepTimerEndOfTrack,
      cancelSleepTimer,
      toggleLikeCurrent,
      toggleLikeTrack,
      refreshLibraryState,
      syncCloudPlaylistsNow,
      scheduleCloudPlaylistSync,
      downloadOffline,
      downloadPlaylistOffline,
      cancelBatchDownload,
      removeOffline,
      clearAllOffline,
      refreshOfflineCache,
      backfillOfflineCoversNow,
      refreshLyrics,
      ensureLyricsLoaded,
      setDynamicThemeEnabled,
      setAudioQuality,
      setAutoCellularDataSaver,
      setWifiOnlyBackground,
      setManualOfflineMode,
      notifyOffline,
      clearOfflineNotice,
      openTrackMenu,
      closeTrackMenu,
      clearError,
    }),
    [
      currentTrack,
      currentStream,
      queue,
      queueIndex,
      isPlaying,
      isBuffering,
      isDeviceOffline,
      manualOfflineMode,
      isOfflineMode,
      connectionType,
      offlineNotice,
      shuffle,
      shuffleMode,
      smartTrackUids,
      smartShuffleLoading,
      repeat,
      sleepTimerMode,
      sleepTimerEndMs,
      lyrics,
      lyricsLoading,
      likedTracks,
      likedUids,
      playlists,
      playlistOfflineCounts,
      offlineUids,
      downloadingUids,
      offlineEntries,
      offlineBytes,
      missingOfflineCoverCount,
      backfillingCovers,
      batchDownload,
      palette,
      dynamicThemeEnabled,
      audioQuality,
      effectiveAudioQuality,
      autoCellularDataSaver,
      isCellularSaverActive,
      wifiOnlyBackground,
      menuTrack,
      menuTrackContext,
      errorMessage,
      playTrack,
      playNext,
      addToQueue,
      removeFromQueue,
      reorderQueue,
      jumpToQueueIndex,
      clearUpcomingQueue,
      togglePlayPause,
      nextTrack,
      previousTrack,
      seekToMs,
      toggleShuffle,
      cycleRepeat,
      setSleepTimerMinutes,
      setSleepTimerEndOfTrack,
      cancelSleepTimer,
      toggleLikeCurrent,
      toggleLikeTrack,
      refreshLibraryState,
      syncCloudPlaylistsNow,
      scheduleCloudPlaylistSync,
      downloadOffline,
      downloadPlaylistOffline,
      cancelBatchDownload,
      removeOffline,
      clearAllOffline,
      refreshOfflineCache,
      backfillOfflineCoversNow,
      refreshLyrics,
      ensureLyricsLoaded,
      setDynamicThemeEnabled,
      setAudioQuality,
      setAutoCellularDataSaver,
      setWifiOnlyBackground,
      setManualOfflineMode,
      notifyOffline,
      clearOfflineNotice,
      openTrackMenu,
      closeTrackMenu,
      clearError,
    ]
  );

  return <PlayerContext.Provider value={value}>{children}</PlayerContext.Provider>;
}

export function usePlayer(): PlayerContextValue {
  const ctx = useContext(PlayerContext);
  if (!ctx) {
    throw new Error('usePlayer must be used within PlayerProvider');
  }
  return ctx;
}
