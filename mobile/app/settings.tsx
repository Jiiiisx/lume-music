import React, { useEffect, useState } from 'react';
import {
  ActivityIndicator,
  Alert,
  Pressable,
  ScrollView,
  StyleSheet,
  Switch,
  Text,
  TextInput,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useRouter } from 'expo-router';
import { LumeCore } from '../modules/lume-core';
import { AmbientBackdrop } from '../src/components/AmbientBackdrop';
import { QrScannerModal } from '../src/components/QrScannerModal';
import { usePlayer } from '../src/context/PlayerContext';
import {
  clearSavedSyncCode,
  formatSyncSummary,
  loadSavedSyncCode,
  loadSyncMeta,
  saveSyncCode,
} from '../src/services/cloudSync';
import {
  clearSpotifySession,
  connectSpotifyMobile,
  loadSpotifyClientId,
  loadSpotifyTokenSet,
  syncSpotifyNow,
} from '../src/services/spotifyAuth';
import { LumeTheme } from '../src/theme';
import {
  formatBytes,
  type AudioQuality,
  type CloudSyncMode,
  type HealthCheckDto,
  type ParsedSyncCodeDto,
  type StreamCacheStatsDto,
} from '../src/types';

const QUALITY_OPTIONS: { value: AudioQuality; label: string; desc: string }[] = [
  { value: 'low', label: 'Hemat', desc: '~64 kbps' },
  { value: 'standard', label: 'Standar', desc: '~128 kbps' },
  { value: 'high', label: 'Tinggi', desc: 'Maksimal' },
];

export default function SettingsModal() {
  const router = useRouter();
  const {
    dynamicThemeEnabled,
    setDynamicThemeEnabled,
    audioQuality,
    setAudioQuality,
    autoCellularDataSaver,
    setAutoCellularDataSaver,
    isCellularSaverActive,
    wifiOnlyBackground,
    setWifiOnlyBackground,
    isDeviceOffline,
    manualOfflineMode,
    isOfflineMode,
    connectionType,
    setManualOfflineMode,
    notifyOffline,
    offlineEntries,
    offlineBytes,
    clearAllOffline,
    refreshLibraryState,
    syncCloudPlaylistsNow,
  } = usePlayer();

  const [clientId, setClientId] = useState('');
  const [spotifyConnected, setSpotifyConnected] = useState(false);
  const [health, setHealth] = useState<HealthCheckDto | null>(null);
  const [streamCacheStats, setStreamCacheStats] = useState<StreamCacheStatsDto | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [syncInfo, setSyncInfo] = useState<ParsedSyncCodeDto | null>(null);
  const [syncStatusText, setSyncStatusText] = useState<string | null>(null);
  const [syncCodeInput, setSyncCodeInput] = useState('');
  const [qrOpen, setQrOpen] = useState(false);

  useEffect(() => {
    void (async () => {
      const [cid, token, savedCode, savedMeta] = await Promise.all([
        loadSpotifyClientId(),
        loadSpotifyTokenSet(),
        loadSavedSyncCode(),
        loadSyncMeta(),
      ]);
      setClientId(cid);
      setSpotifyConnected(token !== null);
      if (savedMeta?.lastSummary) {
        setSyncStatusText(savedMeta.lastSummary);
      }
      if (LumeCore.isAvailable()) {
        try {
          const [h, sc] = await Promise.all([
            LumeCore.healthCheck(),
            LumeCore.streamCacheStats().catch(() => null),
          ]);
          setHealth(h);
          if (sc) setStreamCacheStats(sc);
        } catch {
          // Ignore.
        }
        if (savedCode) {
          try {
            setSyncInfo(await LumeCore.parseSyncCode(savedCode));
          } catch {
            // Ignore malformed legacy value.
          }
        }
      }
    })();
  }, []);

  const completePairing = async (
    trimmed: string,
    mode: CloudSyncMode
  ) => {
    setBusy(
      mode === 'pull_replace'
        ? 'Menyamakan playlist iPhone mengikuti PC/Cloud...'
        : 'Menghubungkan & menggabungkan playlist...'
    );
    try {
      const parsed = await saveSyncCode(trimmed);
      setSyncInfo(parsed);
      setSyncCodeInput('');
      if (!isOfflineMode) {
        const report = await syncCloudPlaylistsNow(false, mode);
        if (report) {
          const summary = formatSyncSummary(report, mode);
          setSyncStatusText(summary);
          Alert.alert('Cloud Sync Aktif', summary);
        }
      } else {
        setSyncStatusText('Terhubung (menunggu koneksi internet untuk sync pertama).');
        Alert.alert('Cloud Sync Terhubung', 'Sinkronisasi otomatis berjalan begitu online.');
      }
    } catch (err) {
      Alert.alert('Pairing Gagal', err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handlePairSyncCode = async (rawCode: string) => {
    const trimmed = rawCode.trim();
    if (!trimmed) {
      Alert.alert('Cloud Sync', 'Tempel Sync Code dari Lume Music Desktop terlebih dahulu.');
      return;
    }
    try {
      await LumeCore.parseSyncCode(trimmed);
    } catch (err) {
      Alert.alert('Sync Code Tidak Valid', err instanceof Error ? err.message : String(err));
      return;
    }
    if (isOfflineMode) {
      await completePairing(trimmed, 'merge');
      return;
    }
    Alert.alert(
      'Pilih Mode Sinkronisasi Awal',
      'Ingin menyamakan daftar playlist iPhone agar 100% mengikuti PC/Cloud, atau menggabungkannya?\n\nFile lagu offline yang sudah diunduh di iPhone tetap 100% aman.',
      [
        {
          text: 'Ikuti PC / Cloud (Disarankan)',
          onPress: () => void completePairing(trimmed, 'pull_replace'),
        },
        {
          text: 'Gabungkan (Smart Merge)',
          onPress: () => void completePairing(trimmed, 'merge'),
        },
        { text: 'Batal', style: 'cancel' },
      ]
    );
  };

  const handleSyncCloudWithMode = async (mode: CloudSyncMode) => {
    if (isOfflineMode) {
      notifyOffline('Hubungkan internet untuk menyinkronkan playlist cloud.');
      return;
    }
    setBusy(
      mode === 'pull_replace'
        ? 'Menyamakan playlist iPhone mengikuti Cloud...'
        : mode === 'force_push'
          ? 'Menimpa Cloud dengan playlist perangkat ini...'
          : 'Menyinkronkan playlist terenkripsi...'
    );
    try {
      const report = await syncCloudPlaylistsNow(false, mode);
      if (report) {
        const summary = formatSyncSummary(report, mode);
        setSyncStatusText(summary);
        if (mode !== 'merge') {
          Alert.alert('Sinkronisasi Selesai', summary);
        }
      }
    } catch (err) {
      Alert.alert('Cloud Sync Gagal', err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleConfirmPullReplace = () => {
    Alert.alert(
      'Ikuti PC / Cloud?',
      'Daftar playlist di iPhone akan diganti agar 100% identik dengan PC/Cloud (menghapus duplikat atau playlist lama di iPhone).\n\nSemua lagu offline yang sudah diunduh tetap aman.',
      [
        { text: 'Batal', style: 'cancel' },
        {
          text: 'Ikuti Cloud',
          onPress: () => void handleSyncCloudWithMode('pull_replace'),
        },
      ]
    );
  };

  const handleConfirmForcePush = () => {
    Alert.alert(
      'Timpa Cloud dari iPhone?',
      'Seluruh daftar playlist di Cloud akan diganti mengikuti daftar playlist iPhone saat ini. Perangkat lain akan ikut menyesuaikan saat sync berikutnya.',
      [
        { text: 'Batal', style: 'cancel' },
        {
          text: 'Timpa Cloud',
          style: 'destructive',
          onPress: () => void handleSyncCloudWithMode('force_push'),
        },
      ]
    );
  };

  const handleUnlinkCloudSync = () => {
    Alert.alert(
      'Putuskan Cloud Playlist Sync?',
      'Playlist yang sudah ada di iPhone tetap aman, tetapi perubahan berikutnya tidak lagi tersinkron dengan Desktop.',
      [
        { text: 'Batal', style: 'cancel' },
        {
          text: 'Putuskan',
          style: 'destructive',
          onPress: () => {
            void (async () => {
              await clearSavedSyncCode();
              setSyncInfo(null);
              setSyncStatusText(null);
            })();
          },
        },
      ]
    );
  };

  const handleConnectSpotify = async () => {
    if (isOfflineMode) {
      notifyOffline('Hubungkan internet untuk login ke Spotify.');
      return;
    }
    setBusy('Menghubungkan ke Spotify...');
    try {
      await connectSpotifyMobile(clientId);
      setSpotifyConnected(true);
      const summary = await syncSpotifyNow();
      await refreshLibraryState();
      Alert.alert(
        'Spotify Terhubung',
        `Halo ${summary.display_name}! ${summary.liked_count} Liked Songs & ${summary.playlist_count} playlist disinkronkan.`
      );
    } catch (err) {
      Alert.alert('Spotify', err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleSyncSpotify = async () => {
    if (isOfflineMode) {
      notifyOffline('Hubungkan internet untuk menyinkronkan library Spotify.');
      return;
    }
    setBusy('Menyinkronkan Spotify...');
    try {
      const summary = await syncSpotifyNow();
      await refreshLibraryState();
      Alert.alert(
        'Sync Selesai',
        `${summary.liked_count} Liked Songs & ${summary.playlist_count} playlist diperbarui.`
      );
    } catch (err) {
      Alert.alert('Sync Gagal', err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleClearOffline = () => {
    Alert.alert(
      'Hapus Semua Cache Offline?',
      `Ini akan menghapus ${offlineEntries.length} file lagu (${formatBytes(offlineBytes)}) dari penyimpanan iPhone.`,
      [
        { text: 'Batal', style: 'cancel' },
        {
          text: 'Hapus Semua',
          style: 'destructive',
          onPress: () => void clearAllOffline(),
        },
      ]
    );
  };

  return (
    <AmbientBackdrop>
      <SafeAreaView style={styles.root}>
        <View style={styles.header}>
          <Pressable onPress={() => router.back()} style={styles.closeBtn} hitSlop={10}>
            <Ionicons name="chevron-down" size={22} color="#FFFFFF" />
          </Pressable>
          <Text style={styles.title}>Settings</Text>
          <View style={{ width: 36 }} />
        </View>

        <ScrollView contentContainerStyle={styles.content} showsVerticalScrollIndicator={false}>
          {busy && (
            <View style={styles.busyRow}>
              <ActivityIndicator size="small" color="#FFFFFF" />
              <Text style={styles.busyText}>{busy}</Text>
            </View>
          )}

          <View style={styles.panel}>
            <View style={styles.panelTitleRow}>
              <Text style={styles.panelTitle}>Cloud Playlist Sync (E2EE)</Text>
              <View
                style={[
                  styles.statusBadge,
                  syncInfo ? styles.statusBadgeOnline : styles.statusBadgeOffline,
                ]}
              >
                <Ionicons
                  name={syncInfo ? 'cloud-done' : 'qr-code-outline'}
                  size={12}
                  color={syncInfo ? LumeTheme.emerald : LumeTheme.amber}
                />
                <Text
                  style={[
                    styles.statusBadgeText,
                    { color: syncInfo ? '#6EE7B7' : '#FDE68A' },
                  ]}
                >
                  {syncInfo ? 'Terhubung' : 'Belum Dipair'}
                </Text>
              </View>
            </View>
            <Text style={styles.rowDesc}>
              Sinkronisasi playlist Spotify & YouTube Music dua arah dengan Laptop tanpa login
              (enkripsi end-to-end AES-256-GCM).
            </Text>

            {syncInfo ? (
              <>
                <Text style={styles.rowDesc}>
                  Vault <Text style={styles.mono}>{syncInfo.vault_id_preview}</Text> •{' '}
                  {syncInfo.relay_url}
                </Text>
                {syncStatusText && (
                  <Text style={[styles.rowDesc, { color: '#6EE7B7' }]}>{syncStatusText}</Text>
                )}
                <View style={styles.btnRow}>
                  <Pressable
                    onPress={() => void handleSyncCloudWithMode('merge')}
                    style={[styles.btn, { flex: 1, backgroundColor: '#FFFFFF' }]}
                  >
                    <Text style={styles.btnTextDark}>Sync Now</Text>
                  </Pressable>
                  <Pressable onPress={() => setQrOpen(true)} style={[styles.btn, styles.ghostBtn]}>
                    <Ionicons name="qr-code-outline" size={16} color="#FFFFFF" />
                  </Pressable>
                  <Pressable onPress={handleUnlinkCloudSync} style={styles.dangerIconBtn}>
                    <Ionicons name="unlink-outline" size={18} color={LumeTheme.rose} />
                  </Pressable>
                </View>
                <View style={styles.btnRow}>
                  <Pressable
                    onPress={handleConfirmPullReplace}
                    style={[styles.btn, styles.ghostBtn, { flex: 1, flexDirection: 'row', gap: 6 }]}
                  >
                    <Ionicons name="cloud-download-outline" size={15} color="#FFFFFF" />
                    <Text style={styles.btnTextWhite}>Ikuti Cloud</Text>
                  </Pressable>
                  <Pressable
                    onPress={handleConfirmForcePush}
                    style={[styles.btn, styles.ghostBtn, { flex: 1, flexDirection: 'row', gap: 6 }]}
                  >
                    <Ionicons name="cloud-upload-outline" size={15} color="#FFFFFF" />
                    <Text style={styles.btnTextWhite}>Timpa Cloud</Text>
                  </Pressable>
                </View>
              </>
            ) : (
              <>
                <Pressable
                  onPress={() => setQrOpen(true)}
                  style={[styles.btn, { backgroundColor: '#FFFFFF', flexDirection: 'row', gap: 8 }]}
                >
                  <Ionicons name="qr-code-outline" size={17} color={LumeTheme.inkDark} />
                  <Text style={styles.btnTextDark}>Scan QR Code dari Desktop</Text>
                </Pressable>
                <TextInput
                  value={syncCodeInput}
                  onChangeText={setSyncCodeInput}
                  placeholder="Atau tempel Sync Code (lume-sync-v1:...)"
                  placeholderTextColor={LumeTheme.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  style={styles.input}
                />
                <Pressable
                  onPress={() => void handlePairSyncCode(syncCodeInput)}
                  style={[styles.btn, styles.ghostBtn]}
                >
                  <Text style={styles.btnTextWhite}>Hubungkan Sync Code</Text>
                </Pressable>
              </>
            )}
          </View>

          <View style={styles.panel}>
            <View style={styles.panelTitleRow}>
              <Text style={styles.panelTitle}>Koneksi & Mode Offline</Text>
              <View
                style={[
                  styles.statusBadge,
                  isOfflineMode ? styles.statusBadgeOffline : styles.statusBadgeOnline,
                ]}
              >
                <Ionicons
                  name={isOfflineMode ? 'cloud-offline' : 'wifi'}
                  size={12}
                  color={isOfflineMode ? LumeTheme.amber : LumeTheme.emerald}
                />
                <Text
                  style={[
                    styles.statusBadgeText,
                    { color: isOfflineMode ? '#FDE68A' : '#6EE7B7' },
                  ]}
                >
                  {isDeviceOffline
                    ? 'Offline (Tidak Ada Sinyal)'
                    : manualOfflineMode
                      ? 'Offline Manual'
                      : connectionType === 'wifi'
                        ? 'Online • Wi-Fi'
                        : connectionType === 'cellular'
                          ? 'Online • Seluler'
                          : 'Online'}
                </Text>
              </View>
            </View>
            <View style={styles.switchRow}>
              <View style={{ flex: 1 }}>
                <Text style={styles.rowTitle}>Mode Offline Manual</Text>
                <Text style={styles.rowDesc}>
                  Paksa hanya memutar lagu yang sudah diunduh & nonaktifkan Trending / Explore
                  online (hemat kuota). Deteksi Airplane Mode tetap berjalan otomatis.
                </Text>
              </View>
              <Switch
                value={manualOfflineMode}
                onValueChange={(v) => void setManualOfflineMode(v)}
                trackColor={{ false: 'rgba(255,255,255,0.16)', true: LumeTheme.amber }}
                thumbColor="#FFFFFF"
              />
            </View>
            <View style={styles.divider} />
            <View style={styles.switchRow}>
              <View style={{ flex: 1 }}>
                <Text style={styles.rowTitle}>Auto Hemat di Data Seluler</Text>
                <Text style={styles.rowDesc}>
                  {isCellularSaverActive
                    ? 'Aktif sekarang: audio otomatis Hemat (~64 kbps), lirik on-demand saat tab Lyrics dibuka, prefetch ditunda, dan gambar dikecilkan.'
                    : 'Saat memakai jaringan seluler, otomatis turunkan kualitas ke Hemat (~64 kbps), tunda prefetch lagu berikutnya, dan muat lirik hanya saat dibuka.'}
                </Text>
              </View>
              <Switch
                value={autoCellularDataSaver}
                onValueChange={(v) => void setAutoCellularDataSaver(v)}
                trackColor={{ false: 'rgba(255,255,255,0.16)', true: LumeTheme.emerald }}
                thumbColor="#FFFFFF"
              />
            </View>
            <View style={styles.divider} />
            <View>
              <Text style={styles.rowTitle}>Kualitas Audio Streaming (Wi-Fi / Default)</Text>
              <Text style={styles.rowDesc}>
                {isCellularSaverActive
                  ? 'Saat ini sedang memakai Data Seluler — kualitas otomatis diturunkan ke Hemat.'
                  : 'Lagu yang selesai diputar otomatis di-cache (hingga 250 MB) agar replay menggunakan 0 byte kuota.'}
              </Text>
              <View style={styles.qualityRow}>
                {QUALITY_OPTIONS.map((opt) => {
                  const active = audioQuality === opt.value;
                  return (
                    <Pressable
                      key={opt.value}
                      onPress={() => void setAudioQuality(opt.value)}
                      style={[styles.qualityPill, active && styles.qualityPillActive]}
                    >
                      <Text style={[styles.qualityLabel, active && styles.qualityLabelActive]}>
                        {opt.label}
                      </Text>
                      <Text style={[styles.qualitySub, active && styles.qualitySubActive]}>
                        {opt.desc}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>
            <View style={styles.divider} />
            <View style={styles.switchRow}>
              <View style={{ flex: 1 }}>
                <Text style={styles.rowTitle}>Tunda Background di Data Seluler</Text>
                <Text style={styles.rowDesc}>
                  Hanya jalankan backfill cover otomatis, enrichment cover playlist, dan auto Cloud
                  Sync saat terhubung ke Wi-Fi.
                </Text>
              </View>
              <Switch
                value={wifiOnlyBackground}
                onValueChange={(v) => void setWifiOnlyBackground(v)}
                trackColor={{ false: 'rgba(255,255,255,0.16)', true: LumeTheme.emerald }}
                thumbColor="#FFFFFF"
              />
            </View>
          </View>

          <View style={styles.panel}>
            <Text style={styles.panelTitle}>Tampilan (Liquid Glass)</Text>
            <View style={styles.switchRow}>
              <View style={{ flex: 1 }}>
                <Text style={styles.rowTitle}>Dynamic Album Backdrop</Text>
                <Text style={styles.rowDesc}>
                  Latar belakang blur & warna dinamis mengikuti cover album lagu yang sedang diputar
                  seperti versi Desktop.
                </Text>
              </View>
              <Switch
                value={dynamicThemeEnabled}
                onValueChange={(v) => void setDynamicThemeEnabled(v)}
                trackColor={{ false: 'rgba(255,255,255,0.16)', true: LumeTheme.emerald }}
                thumbColor="#FFFFFF"
              />
            </View>
          </View>

          <View style={styles.panel}>
            <Text style={styles.panelTitle}>Spotify Sync</Text>
            <Text style={styles.rowDesc}>
              Tambahkan Redirect URI{' '}
              <Text style={styles.mono}>lumemusic://callback</Text>{' '}
              di Spotify Developer Dashboard, lalu masukkan Client ID kamu.
            </Text>
            <TextInput
              value={clientId}
              onChangeText={setClientId}
              placeholder="Spotify Client ID"
              placeholderTextColor={LumeTheme.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              style={styles.input}
            />
            <View style={styles.btnRow}>
              <Pressable
                onPress={() => void handleConnectSpotify()}
                style={[styles.btn, { flex: 1, backgroundColor: LumeTheme.spotify }]}
              >
                <Text style={styles.btnTextWhite}>
                  {spotifyConnected ? 'Reconnect' : 'Connect Spotify'}
                </Text>
              </Pressable>
              {spotifyConnected && (
                <>
                  <Pressable
                    onPress={() => void handleSyncSpotify()}
                    style={[styles.btn, { flex: 1, backgroundColor: '#FFFFFF' }]}
                  >
                    <Text style={styles.btnTextDark}>Sync Now</Text>
                  </Pressable>
                  <Pressable
                    onPress={async () => {
                      await clearSpotifySession();
                      setSpotifyConnected(false);
                    }}
                    style={styles.dangerIconBtn}
                  >
                    <Ionicons name="log-out-outline" size={18} color={LumeTheme.rose} />
                  </Pressable>
                </>
              )}
            </View>
          </View>

          <View style={styles.panel}>
            <Text style={styles.panelTitle}>Penyimpanan & Cache Audio</Text>
            <Text style={styles.rowDesc}>
              Offline Permanen: {offlineEntries.length} lagu • {formatBytes(offlineBytes)} terpakai
            </Text>
            {streamCacheStats && (
              <Text style={styles.rowDesc}>
                Cache Streaming Otomatis (LRU): {streamCacheStats.track_count} lagu •{' '}
                {formatBytes(streamCacheStats.total_bytes)} / {formatBytes(streamCacheStats.max_bytes)}
              </Text>
            )}
            {streamCacheStats && streamCacheStats.total_bytes > 0 && (
              <Pressable
                onPress={() => {
                  void (async () => {
                    await LumeCore.clearStreamCache().catch(() => {});
                    const next = await LumeCore.streamCacheStats().catch(() => null);
                    if (next) setStreamCacheStats(next);
                  })();
                }}
                style={[styles.btn, styles.ghostBtn, { flexDirection: 'row', gap: 8 }]}
              >
                <Ionicons name="sparkles-outline" size={16} color="#FFFFFF" />
                <Text style={styles.btnTextWhite}>Bersihkan Cache Streaming (Aman untuk Offline)</Text>
              </Pressable>
            )}
            {offlineEntries.length > 0 && (
              <Pressable onPress={handleClearOffline} style={styles.clearBtn}>
                <Ionicons name="trash-outline" size={17} color={LumeTheme.rose} />
                <Text style={styles.clearBtnText}>Hapus Semua File Offline</Text>
              </Pressable>
            )}
          </View>

          <View style={styles.panel}>
            <Text style={styles.panelTitle}>Diagnostik Engine</Text>
            <Text style={styles.rowDesc}>
              {health
                ? `Lume Rust Core v${health.version} (${health.target_os})\nAudio Engine: Native iOS AVPlayer + MPRemoteCommandCenter`
                : 'Native Rust Core tidak aktif.'}
            </Text>
          </View>
        </ScrollView>
        <QrScannerModal
          visible={qrOpen}
          onClose={() => setQrOpen(false)}
          onScanned={(code) => {
            setQrOpen(false);
            void handlePairSyncCode(code);
          }}
        />
      </SafeAreaView>
    </AmbientBackdrop>
  );
}

const styles = StyleSheet.create({
  root: {
    flex: 1,
  },
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: 16,
    paddingVertical: 10,
    borderBottomWidth: StyleSheet.hairlineWidth,
    borderBottomColor: 'rgba(255, 255, 255, 0.14)',
  },
  closeBtn: {
    width: 36,
    height: 36,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.15)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  title: {
    color: '#FFFFFF',
    fontSize: 18,
    fontWeight: '800',
  },
  content: {
    padding: 16,
    gap: 14,
    paddingBottom: 48,
  },
  busyRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    padding: 12,
    borderRadius: 14,
    backgroundColor: 'rgba(255, 255, 255, 0.09)',
  },
  busyText: {
    color: '#FFFFFF',
    fontSize: 13,
  },
  panel: {
    padding: 16,
    borderRadius: 20,
    backgroundColor: 'rgba(255, 255, 255, 0.08)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.14)',
    gap: 10,
  },
  panelTitle: {
    color: '#FFFFFF',
    fontSize: 15.5,
    fontWeight: '800',
  },
  panelTitleRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: 8,
  },
  statusBadge: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    paddingHorizontal: 9,
    paddingVertical: 4,
    borderRadius: 999,
    borderWidth: 1,
  },
  statusBadgeOnline: {
    backgroundColor: 'rgba(16, 185, 129, 0.14)',
    borderColor: 'rgba(16, 185, 129, 0.30)',
  },
  statusBadgeOffline: {
    backgroundColor: 'rgba(251, 191, 36, 0.14)',
    borderColor: 'rgba(251, 191, 36, 0.30)',
  },
  statusBadgeText: {
    fontSize: 11,
    fontWeight: '800',
  },
  switchRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
  },
  divider: {
    height: StyleSheet.hairlineWidth,
    backgroundColor: 'rgba(255, 255, 255, 0.12)',
    marginVertical: 2,
  },
  qualityRow: {
    flexDirection: 'row',
    gap: 8,
    marginTop: 10,
  },
  qualityPill: {
    flex: 1,
    paddingVertical: 9,
    paddingHorizontal: 8,
    borderRadius: 14,
    alignItems: 'center',
    backgroundColor: 'rgba(255, 255, 255, 0.07)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.14)',
  },
  qualityPillActive: {
    backgroundColor: '#FFFFFF',
    borderColor: '#FFFFFF',
  },
  qualityLabel: {
    color: '#FFFFFF',
    fontSize: 13,
    fontWeight: '700',
  },
  qualityLabelActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  qualitySub: {
    color: LumeTheme.textMuted,
    fontSize: 11,
    marginTop: 2,
  },
  qualitySubActive: {
    color: 'rgba(10, 12, 18, 0.72)',
    fontWeight: '600',
  },
  rowTitle: {
    color: '#FFFFFF',
    fontSize: 14.5,
    fontWeight: '600',
  },
  rowDesc: {
    color: LumeTheme.textSecondary,
    fontSize: 12.5,
    lineHeight: 18,
    marginTop: 2,
  },
  mono: {
    color: '#FFFFFF',
    fontWeight: '700',
  },
  input: {
    backgroundColor: 'rgba(0, 0, 0, 0.36)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    borderRadius: 14,
    paddingHorizontal: 13,
    height: 44,
    color: '#FFFFFF',
    fontSize: 14,
  },
  btnRow: {
    flexDirection: 'row',
    gap: 8,
  },
  btn: {
    height: 42,
    borderRadius: 999,
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: 14,
  },
  btnTextWhite: {
    color: '#FFFFFF',
    fontWeight: '800',
    fontSize: 13.5,
  },
  btnTextDark: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
    fontSize: 13.5,
  },
  ghostBtn: {
    backgroundColor: 'rgba(255, 255, 255, 0.11)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
  },
  dangerIconBtn: {
    width: 42,
    height: 42,
    borderRadius: 21,
    backgroundColor: 'rgba(244, 63, 94, 0.18)',
    borderWidth: 1,
    borderColor: 'rgba(244, 63, 94, 0.34)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  clearBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 8,
    backgroundColor: 'rgba(244, 63, 94, 0.18)',
    borderWidth: 1,
    borderColor: 'rgba(244, 63, 94, 0.34)',
    borderRadius: 999,
    height: 42,
  },
  clearBtnText: {
    color: '#FECDD3',
    fontWeight: '700',
    fontSize: 13.5,
  },
});
