import React, { useEffect, useState } from 'react';
import {
  ActivityIndicator,
  Alert,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useLocalSearchParams, useRouter } from 'expo-router';
import { LumeCore } from '../../modules/lume-core';
import { AmbientBackdrop } from '../../src/components/AmbientBackdrop';
import { ArtworkImage } from '../../src/components/ArtworkImage';
import { BatchDownloadBanner } from '../../src/components/BatchDownloadBanner';
import { OfflineStateCard } from '../../src/components/OfflineStateCard';
import { TrackRow } from '../../src/components/TrackRow';
import { usePlayer } from '../../src/context/PlayerContext';
import { LumeTheme } from '../../src/theme';
import type { RemotePlaylistDetail } from '../../src/types';

export default function RemotePlaylistScreen() {
  const { id, source } = useLocalSearchParams<{ id: string; source?: string }>();
  const router = useRouter();
  const {
    currentTrack,
    offlineUids,
    downloadingUids,
    isOfflineMode,
    playTrack,
    downloadOffline,
    downloadPlaylistOffline,
    toggleLikeTrack,
    refreshLibraryState,
    scheduleCloudPlaylistSync,
  } = usePlayer();

  const [detail, setDetail] = useState<RemotePlaylistDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!id) return;
    if (isOfflineMode) {
      setLoading(false);
      return;
    }
    setLoading(true);
    setError(null);
    const fetcher =
      source === 'Spotify'
        ? LumeCore.getSpotifyRemotePlaylistDetail(id)
        : LumeCore.getYtmPlaylistDetail(id);
    fetcher
      .then((loaded) => {
        setDetail(loaded);
        if (source === 'Spotify' && loaded.tracks.length > 0) {
          LumeCore.enrichSpotifyArtwork(loaded.tracks, 24)
            .then((map) => {
              if (Object.keys(map).length === 0) return;
              setDetail((prev) =>
                prev
                  ? {
                      ...prev,
                      tracks: prev.tracks.map((t) =>
                        map[t.uid] ? { ...t, artwork_ref: map[t.uid] } : t
                      ),
                    }
                  : prev
              );
            })
            .catch(() => {});
        }
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setLoading(false));
  }, [id, isOfflineMode, source]);

  const handleSaveToLibrary = async () => {
    if (!detail) return;
    setSaving(true);
    try {
      const saved =
        detail.source === 'Spotify'
          ? await LumeCore.importSpotifyPlaylistUrl(detail.source_url)
          : await LumeCore.importYtmPlaylistUrl(detail.id);
      await refreshLibraryState();
      scheduleCloudPlaylistSync();
      Alert.alert(
        'Tersimpan',
        `Playlist "${saved.name}" (${saved.track_count} lagu) masuk ke Library.`
      );
    } catch (e) {
      Alert.alert('Gagal', e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <AmbientBackdrop>
      <SafeAreaView style={styles.root} edges={['top']}>
        <View style={styles.topBar}>
          <Pressable onPress={() => router.back()} style={styles.backBtn}>
            <Ionicons name="chevron-back" size={22} color="#FFFFFF" />
            <Text style={styles.backText}>Kembali</Text>
          </Pressable>
        </View>

        <BatchDownloadBanner />

        {isOfflineMode && !detail ? (
          <View style={{ paddingHorizontal: 16, paddingTop: 24 }}>
            <OfflineStateCard
              title="Playlist online butuh internet"
              description="Hubungkan internet untuk membuka playlist ini, atau putar koleksi yang sudah diunduh di tab Offline."
              primaryLabel="Buka Lagu Offline"
              onPrimaryPress={() => router.replace('/(tabs)/offline')}
            />
          </View>
        ) : loading ? (
          <ActivityIndicator size="large" color="#FFFFFF" style={{ marginTop: 64 }} />
        ) : error || !detail ? (
          <Text style={styles.error}>{error ?? 'Playlist tidak ditemukan.'}</Text>
        ) : (
          <ScrollView contentContainerStyle={styles.content} showsVerticalScrollIndicator={false}>
            <View style={styles.hero}>
              <ArtworkImage
                uri={detail.cover_url}
                style={styles.cover}
                iconName="musical-notes"
                iconSize={56}
                iconColor="rgba(255,255,255,0.6)"
              />
              <Text style={styles.title}>{detail.name}</Text>
              <Text style={styles.sub}>
                {detail.owner ?? (detail.source === 'Spotify' ? 'Spotify' : 'YouTube Music')} •{' '}
                {detail.tracks.length} lagu
              </Text>
              <View style={styles.btnRow}>
                {detail.tracks.length > 0 && (
                  <Pressable
                    onPress={() => void playTrack(detail.tracks[0], detail.tracks, false, false)}
                    style={styles.playBtn}
                  >
                    <Ionicons name="play" size={16} color={LumeTheme.inkDark} />
                    <Text style={styles.playBtnText}>Putar</Text>
                  </Pressable>
                )}
                <Pressable
                  onPress={() => void handleSaveToLibrary()}
                  style={styles.glassBtn}
                  disabled={saving}
                >
                  <Ionicons name="bookmark-outline" size={16} color="#FFFFFF" />
                  <Text style={styles.glassBtnText}>
                    {saving ? 'Menyimpan...' : 'Simpan'}
                  </Text>
                </Pressable>
                {detail.tracks.length > 0 && (
                  <Pressable
                    onPress={() => void downloadPlaylistOffline(detail.name, detail.tracks)}
                    style={styles.glassBtn}
                  >
                    <Ionicons name="cloud-download-outline" size={16} color="#FFFFFF" />
                    <Text style={styles.glassBtnText}>Offline</Text>
                  </Pressable>
                )}
              </View>
            </View>

            <View style={styles.glassListBox}>
              {detail.tracks.map((track, idx) => (
                <TrackRow
                  key={track.uid}
                  track={track}
                  rank={idx + 1}
                  isActive={currentTrack?.uid === track.uid}
                  isOffline={offlineUids.has(track.uid)}
                  isDownloading={downloadingUids.has(track.uid)}
                  onPress={() => void playTrack(track, detail.tracks)}
                  onDownloadPress={() => void downloadOffline(track)}
                  onLikePress={() => void toggleLikeTrack(track)}
                />
              ))}
            </View>
          </ScrollView>
        )}
      </SafeAreaView>
    </AmbientBackdrop>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
  topBar: { paddingHorizontal: 14, paddingVertical: 8 },
  backBtn: { flexDirection: 'row', alignItems: 'center', gap: 4 },
  backText: { color: '#FFFFFF', fontSize: 15, fontWeight: '600' },
  error: { color: '#FECDD3', textAlign: 'center', marginTop: 40, paddingHorizontal: 24 },
  content: { paddingBottom: 140 },
  hero: { alignItems: 'center', paddingVertical: 14, paddingHorizontal: 20, gap: 8, marginBottom: 12 },
  cover: {
    width: 194,
    height: 194,
    borderRadius: 22,
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.20)',
  },
  fallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  title: {
    color: '#FFFFFF',
    fontSize: 23,
    fontWeight: '800',
    textAlign: 'center',
    letterSpacing: -0.4,
  },
  sub: { color: LumeTheme.textSecondary, fontSize: 13 },
  btnRow: {
    flexDirection: 'row',
    gap: 8,
    marginTop: 8,
    width: '100%',
  },
  playBtn: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 6,
    height: 42,
    borderRadius: 999,
    backgroundColor: '#FFFFFF',
  },
  playBtnText: { color: LumeTheme.inkDark, fontWeight: '800', fontSize: 13.5 },
  glassBtn: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 6,
    height: 42,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.11)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
  },
  glassBtnText: { color: '#FFFFFF', fontWeight: '700', fontSize: 13 },
  glassListBox: {
    marginHorizontal: 14,
    paddingVertical: 6,
    paddingHorizontal: 4,
    borderRadius: 20,
    backgroundColor: 'rgba(255, 255, 255, 0.05)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.10)',
  },
});
