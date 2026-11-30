import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  RefreshControl,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useFocusEffect, useRouter } from 'expo-router';
import { LumeCore } from '../../modules/lume-core';
import { AmbientBackdrop } from '../../src/components/AmbientBackdrop';
import { ArtworkImage } from '../../src/components/ArtworkImage';
import { OfflineStateCard } from '../../src/components/OfflineStateCard';
import { TrackRow } from '../../src/components/TrackRow';
import { usePlayer } from '../../src/context/PlayerContext';
import { LumeTheme } from '../../src/theme';
import { isTrackPlayableOffline, type Track, trackArtistDisplay } from '../../src/types';

type ChartProvider = 'ytm' | 'spotify';

function getGreeting(): string {
  const hour = new Date().getHours();
  if (hour < 11) return 'Selamat pagi';
  if (hour < 15) return 'Selamat siang';
  if (hour < 19) return 'Selamat sore';
  return 'Selamat malam';
}

export default function HomeScreen() {
  const router = useRouter();
  const {
    currentTrack,
    offlineUids,
    downloadingUids,
    offlineEntries,
    isOfflineMode,
    manualOfflineMode,
    connectionType,
    wifiOnlyBackground,
    errorMessage,
    playTrack,
    downloadOffline,
    toggleLikeTrack,
    refreshLibraryState,
    notifyOffline,
    clearError,
  } = usePlayer();

  const [chartProvider, setChartProvider] = useState<ChartProvider>('ytm');
  const [indonesia, setIndonesia] = useState(true);
  const [charts, setCharts] = useState<Track[]>([]);
  const [recent, setRecent] = useState<Track[]>([]);
  const [loading, setLoading] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const lastHomeLoadRef = useRef<{ time: number; indonesia: boolean; provider: ChartProvider }>({
    time: 0,
    indonesia: true,
    provider: 'ytm',
  });

  const loadHome = useCallback(
    async (forceRefresh = false) => {
      if (!LumeCore.isAvailable()) return;
      if (isOfflineMode) {
        try {
          const rec = await LumeCore.listRecentTracks(12);
          setRecent(rec);
          void refreshLibraryState();
        } catch {
          // Non-fatal offline.
        } finally {
          setLoading(false);
          setRefreshing(false);
        }
        return;
      }

      const now = Date.now();
      const sameParams =
        lastHomeLoadRef.current.indonesia === indonesia &&
        lastHomeLoadRef.current.provider === chartProvider;
      if (!forceRefresh && charts.length > 0 && sameParams && now - lastHomeLoadRef.current.time < 5000) {
        return;
      }
      if (!forceRefresh && (!sameParams || charts.length === 0)) setLoading(true);
      try {
        const [rec, chartTracks] = await Promise.all([
          LumeCore.listRecentTracks(12),
          chartProvider === 'spotify'
            ? LumeCore.getSpotifyCharts(indonesia, 25, forceRefresh)
            : LumeCore.getCharts(indonesia, 25, forceRefresh),
        ]);
        lastHomeLoadRef.current = { time: Date.now(), indonesia, provider: chartProvider };
        setRecent(rec);
        setCharts(chartTracks);
        void refreshLibraryState();

        // Enrich missing 640x640 HD covers for Spotify Top 50 tracks in the background
        // (skipped automatically on cellular when Wi-Fi Only background mode is enabled).
        if (
          chartProvider === 'spotify' &&
          chartTracks.length > 0 &&
          !(wifiOnlyBackground && connectionType === 'cellular')
        ) {
          LumeCore.enrichSpotifyArtwork(chartTracks, 25)
            .then((map) => {
              if (Object.keys(map).length === 0) return;
              setCharts((prev) =>
                prev.map((t) => (map[t.uid] ? { ...t, artwork_ref: map[t.uid] } : t))
              );
            })
            .catch(() => {});
        }
      } catch {
        // Offline tracks remain accessible even without network.
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [
      chartProvider,
      charts.length,
      connectionType,
      indonesia,
      isOfflineMode,
      refreshLibraryState,
      wifiOnlyBackground,
    ]
  );

  useFocusEffect(
    useCallback(() => {
      void loadHome(false);
    }, [loadHome])
  );

  // Automatically load Trending Charts as soon as the device comes back online.
  const prevOfflineRef = useRef(isOfflineMode);
  useEffect(() => {
    if (prevOfflineRef.current && !isOfflineMode) {
      void loadHome(false);
    }
    prevOfflineRef.current = isOfflineMode;
  }, [isOfflineMode, loadHome]);

  const subtitleText =
    offlineEntries.length > 0
      ? `${getGreeting()} • ${offlineEntries.length} offline`
      : `${getGreeting()} • YTM & Spotify`;

  return (
    <AmbientBackdrop>
      <SafeAreaView style={styles.container} edges={['top']}>
        <ScrollView
          contentContainerStyle={styles.scrollContent}
          showsVerticalScrollIndicator={false}
          refreshControl={
            <RefreshControl
              refreshing={refreshing}
              tintColor="#FFFFFF"
              onRefresh={() => {
                if (isOfflineMode) {
                  notifyOffline('Trending Charts tidak bisa diperbarui saat offline.');
                  void loadHome(false);
                  return;
                }
                setRefreshing(true);
                void loadHome(true);
              }}
            />
          }
        >
          {/* Clean Desktop-inspired Header */}
          <View style={styles.header}>
            <View style={{ flex: 1, minWidth: 0 }}>
              <Text
                style={styles.brand}
                numberOfLines={1}
                adjustsFontSizeToFit
                minimumFontScale={0.82}
              >
                Lume Music
              </Text>
              <Text style={styles.subBrand} numberOfLines={1}>
                {subtitleText}
              </Text>
            </View>

            <View style={styles.headerActions}>
              <Pressable
                onPress={() => router.push('/queue')}
                style={({ pressed }) => [styles.iconCircle, pressed && styles.pressedGlass]}
                accessibilityLabel="Queue"
              >
                <Ionicons name="list" size={18} color="#FFFFFF" />
              </Pressable>
              <Pressable
                onPress={() => router.push('/settings')}
                style={({ pressed }) => [styles.iconCircle, pressed && styles.pressedGlass]}
                accessibilityLabel="Settings"
              >
                <Ionicons name="settings-outline" size={18} color="#FFFFFF" />
              </Pressable>
              <Pressable
                onPress={() => router.push('/driving')}
                style={({ pressed }) => [styles.driveChip, pressed && styles.pressedWhite]}
              >
                <Ionicons name="car-sport" size={14} color={LumeTheme.inkDark} />
                <Text style={styles.driveChipText}>Drive</Text>
              </Pressable>
            </View>
          </View>

          {isOfflineMode && (
            <Pressable
              onPress={() => router.push('/(tabs)/offline')}
              style={({ pressed }) => [styles.offlineBanner, pressed && styles.pressedGlass]}
            >
              <View style={styles.offlineBannerIcon}>
                <Ionicons name="cloud-offline" size={16} color={LumeTheme.amber} />
              </View>
              <View style={{ flex: 1 }}>
                <Text style={styles.offlineBannerTitle}>
                  {manualOfflineMode ? 'Mode Offline Manual Aktif' : 'Kamu sedang offline'}
                </Text>
                <Text style={styles.offlineBannerSub} numberOfLines={1}>
                  Hanya {offlineEntries.length} lagu offline & file lokal yang bisa diputar
                </Text>
              </View>
              <View style={styles.offlineBannerAction}>
                <Text style={styles.offlineBannerActionText}>Offline</Text>
                <Ionicons name="chevron-forward" size={13} color="#FDE68A" />
              </View>
            </Pressable>
          )}

          {errorMessage && (
            <Pressable onPress={clearError} style={styles.errorBanner}>
              <Ionicons name="alert-circle" size={18} color={LumeTheme.rose} />
              <Text style={styles.errorText}>{errorMessage}</Text>
            </Pressable>
          )}

          {/* Horizontal Visual Carousel for Recently Played */}
          {recent.length > 0 && (
            <View style={styles.section}>
              <View style={styles.sectionHeader}>
                <Text style={styles.sectionTitle}>Baru Diputar</Text>
                <Text style={styles.sectionMeta}>{recent.length} lagu</Text>
              </View>
              <ScrollView
                horizontal
                showsHorizontalScrollIndicator={false}
                contentContainerStyle={styles.recentCarousel}
              >
                {recent.slice(0, 10).map((track) => {
                  const isActive = currentTrack?.uid === track.uid;
                  const isOffline = offlineUids.has(track.uid);
                  const playableOffline = isTrackPlayableOffline(track, offlineUids);
                  const unavailable = isOfflineMode && !playableOffline;
                  return (
                    <Pressable
                      key={track.uid}
                      onPress={() => void playTrack(track, recent)}
                      style={({ pressed }) => [
                        styles.recentCard,
                        isActive && styles.recentCardActive,
                        unavailable && styles.recentCardUnavailable,
                        pressed && styles.recentCardPressed,
                      ]}
                    >
                      <View style={styles.recentArtWrap}>
                        <ArtworkImage
                          uri={track.artwork_ref}
                          style={styles.recentArt}
                          iconName="musical-notes"
                          iconSize={32}
                          iconColor="rgba(255,255,255,0.62)"
                        />
                        {isOffline && (
                          <View style={styles.recentOfflineDot}>
                            <Ionicons name="checkmark-circle" size={14} color={LumeTheme.emerald} />
                          </View>
                        )}
                        {unavailable && (
                          <View style={styles.recentOfflineDot}>
                            <Ionicons name="cloud-offline" size={13} color={LumeTheme.amber} />
                          </View>
                        )}
                        {isActive && (
                          <View style={styles.recentPlayingBadge}>
                            <Ionicons name="volume-high" size={12} color={LumeTheme.inkDark} />
                          </View>
                        )}
                      </View>
                      <Text style={styles.recentTitle} numberOfLines={1}>
                        {track.title}
                      </Text>
                      <Text style={styles.recentArtist} numberOfLines={1}>
                        {unavailable ? 'Belum diunduh' : trackArtistDisplay(track)}
                      </Text>
                    </Pressable>
                  );
                })}
              </ScrollView>
            </View>
          )}

          {/* Trending Charts: YouTube Music + Spotify Top 50 (matching Desktop Home) */}
          <View style={styles.section}>
            <View style={styles.sectionHeader}>
              <Text style={styles.sectionTitle}>Trending Charts</Text>
              <View style={[styles.regionToggle, isOfflineMode && styles.controlsOffline]}>
                <Pressable
                  onPress={() => {
                    if (isOfflineMode) {
                      notifyOffline('Trending Charts membutuhkan koneksi internet.');
                      return;
                    }
                    setIndonesia(true);
                  }}
                  style={[styles.regionBtn, indonesia && styles.regionBtnActive]}
                >
                  <Text style={[styles.regionText, indonesia && styles.regionTextActive]}>
                    Indonesia
                  </Text>
                </Pressable>
                <Pressable
                  onPress={() => {
                    if (isOfflineMode) {
                      notifyOffline('Trending Charts membutuhkan koneksi internet.');
                      return;
                    }
                    setIndonesia(false);
                  }}
                  style={[styles.regionBtn, !indonesia && styles.regionBtnActive]}
                >
                  <Text style={[styles.regionText, !indonesia && styles.regionTextActive]}>
                    Global
                  </Text>
                </Pressable>
              </View>
            </View>

            <View style={[styles.providerRow, isOfflineMode && styles.controlsOffline]}>
              <Pressable
                onPress={() => {
                  if (isOfflineMode) {
                    notifyOffline('Trending Charts YouTube Music membutuhkan koneksi internet.');
                    return;
                  }
                  setChartProvider('ytm');
                }}
                style={[styles.providerChip, chartProvider === 'ytm' && styles.providerChipActive]}
              >
                <Ionicons
                  name="play-circle"
                  size={14}
                  color={chartProvider === 'ytm' ? LumeTheme.inkDark : LumeTheme.textSecondary}
                />
                <Text
                  style={[
                    styles.providerText,
                    chartProvider === 'ytm' && styles.providerTextActive,
                  ]}
                >
                  YouTube Music
                </Text>
              </Pressable>
              <Pressable
                onPress={() => {
                  if (isOfflineMode) {
                    notifyOffline('Spotify Top 50 membutuhkan koneksi internet.');
                    return;
                  }
                  setChartProvider('spotify');
                }}
                style={[
                  styles.providerChip,
                  chartProvider === 'spotify' && styles.providerChipActive,
                ]}
              >
                <Ionicons
                  name="disc"
                  size={14}
                  color={chartProvider === 'spotify' ? LumeTheme.inkDark : LumeTheme.spotify}
                />
                <Text
                  style={[
                    styles.providerText,
                    chartProvider === 'spotify' && styles.providerTextActive,
                  ]}
                >
                  Spotify Top 50
                </Text>
              </Pressable>
            </View>

            {isOfflineMode ? (
              <View style={styles.offlineCardPad}>
                <OfflineStateCard
                  compact
                  title="Trending tidak tersedia offline"
                  description="Hubungkan internet untuk memuat Trending Charts YouTube Music & Spotify. Lagu yang sudah diunduh tetap siap diputar."
                  primaryLabel={
                    offlineEntries.length > 0
                      ? `Buka ${offlineEntries.length} Lagu Offline`
                      : 'Buka Tab Offline'
                  }
                  onPrimaryPress={() => router.push('/(tabs)/offline')}
                />
              </View>
            ) : loading ? (
              <View style={styles.glassListBox}>
                <ActivityIndicator
                  size="large"
                  color="#FFFFFF"
                  style={{ marginVertical: 36 }}
                />
              </View>
            ) : charts.length === 0 ? (
              <View style={styles.emptyBox}>
                <Ionicons name="sparkles-outline" size={26} color={LumeTheme.textMuted} />
                <Text style={styles.emptyText}>
                  Tarik ke bawah untuk memuat chart, atau buka tab Explore / Offline.
                </Text>
              </View>
            ) : (
              <View style={styles.glassListBox}>
                {charts.map((track, idx) => (
                  <TrackRow
                    key={track.uid}
                    track={track}
                    rank={idx + 1}
                    isActive={currentTrack?.uid === track.uid}
                    isOffline={offlineUids.has(track.uid)}
                    isDownloading={downloadingUids.has(track.uid)}
                    onPress={() => void playTrack(track, charts)}
                    onDownloadPress={() => void downloadOffline(track)}
                    onLikePress={() => void toggleLikeTrack(track)}
                  />
                ))}
              </View>
            )}
          </View>
        </ScrollView>
      </SafeAreaView>
    </AmbientBackdrop>
  );
}

const styles = StyleSheet.create({
  container: {
    flex: 1,
  },
  scrollContent: {
    paddingBottom: 170,
  },
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: 18,
    marginTop: 10,
    marginBottom: 20,
    gap: 10,
  },
  brand: {
    color: '#FFFFFF',
    fontSize: 25,
    fontWeight: '800',
    letterSpacing: -0.6,
  },
  subBrand: {
    color: LumeTheme.textSecondary,
    fontSize: 12.5,
    marginTop: 2,
    fontWeight: '500',
  },
  headerActions: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
  },
  iconCircle: {
    width: 36,
    height: 36,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  pressedGlass: {
    backgroundColor: 'rgba(255, 255, 255, 0.18)',
  },
  driveChip: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    paddingHorizontal: 13,
    height: 36,
    borderRadius: 999,
    backgroundColor: '#FFFFFF',
  },
  pressedWhite: {
    opacity: 0.86,
  },
  driveChipText: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
    fontSize: 12.5,
  },
  errorBanner: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    marginHorizontal: 16,
    padding: 12,
    borderRadius: 14,
    backgroundColor: 'rgba(244, 63, 94, 0.16)',
    borderWidth: 1,
    borderColor: 'rgba(244, 63, 94, 0.34)',
    marginBottom: 16,
  },
  errorText: {
    color: '#FECDD3',
    fontSize: 13,
    flex: 1,
  },
  section: {
    marginBottom: 24,
  },
  sectionHeader: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: 18,
    marginBottom: 10,
  },
  sectionTitle: {
    color: '#FFFFFF',
    fontSize: 19,
    fontWeight: '800',
    letterSpacing: -0.3,
  },
  sectionMeta: {
    color: LumeTheme.textMuted,
    fontSize: 12,
    fontWeight: '600',
  },
  providerRow: {
    flexDirection: 'row',
    gap: 8,
    paddingHorizontal: 18,
    marginBottom: 12,
  },
  providerChip: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
    paddingHorizontal: 13,
    paddingVertical: 6,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.08)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.13)',
  },
  providerChipActive: {
    backgroundColor: '#FFFFFF',
    borderColor: '#FFFFFF',
  },
  providerText: {
    color: LumeTheme.textSecondary,
    fontSize: 12,
    fontWeight: '700',
  },
  providerTextActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  recentCarousel: {
    paddingHorizontal: 18,
    gap: 12,
  },
  recentCard: {
    width: 138,
    padding: 8,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.07)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.12)',
  },
  recentCardActive: {
    backgroundColor: 'rgba(255, 255, 255, 0.14)',
    borderColor: 'rgba(255, 255, 255, 0.28)',
  },
  recentCardPressed: {
    transform: [{ scale: 0.97 }],
  },
  recentArtWrap: {
    position: 'relative',
    marginBottom: 8,
  },
  recentArt: {
    width: 120,
    height: 120,
    borderRadius: 12,
  },
  artFallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  recentOfflineDot: {
    position: 'absolute',
    top: 6,
    right: 6,
    backgroundColor: 'rgba(8, 10, 16, 0.72)',
    borderRadius: 999,
    padding: 2,
  },
  recentPlayingBadge: {
    position: 'absolute',
    bottom: 6,
    right: 6,
    width: 24,
    height: 24,
    borderRadius: 12,
    backgroundColor: '#FFFFFF',
    alignItems: 'center',
    justifyContent: 'center',
  },
  recentTitle: {
    color: '#FFFFFF',
    fontSize: 13.5,
    fontWeight: '700',
    paddingHorizontal: 2,
  },
  recentArtist: {
    color: LumeTheme.textSecondary,
    fontSize: 11.5,
    marginTop: 2,
    paddingHorizontal: 2,
  },
  regionToggle: {
    flexDirection: 'row',
    backgroundColor: 'rgba(255, 255, 255, 0.09)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.14)',
    borderRadius: 999,
    padding: 3,
  },
  regionBtn: {
    paddingHorizontal: 12,
    paddingVertical: 5,
    borderRadius: 999,
  },
  regionBtnActive: {
    backgroundColor: '#FFFFFF',
  },
  regionText: {
    color: LumeTheme.textSecondary,
    fontSize: 12,
    fontWeight: '700',
  },
  regionTextActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  glassListBox: {
    marginHorizontal: 14,
    paddingVertical: 6,
    paddingHorizontal: 4,
    borderRadius: 20,
    backgroundColor: 'rgba(255, 255, 255, 0.05)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.10)',
  },
  emptyBox: {
    marginHorizontal: 16,
    padding: 24,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.06)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.12)',
    alignItems: 'center',
    gap: 10,
  },
  emptyText: {
    color: LumeTheme.textSecondary,
    fontSize: 13.5,
    lineHeight: 20,
    textAlign: 'center',
  },
  offlineBanner: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 10,
    marginHorizontal: 16,
    marginBottom: 16,
    paddingHorizontal: 13,
    paddingVertical: 11,
    borderRadius: 16,
    backgroundColor: 'rgba(251, 191, 36, 0.12)',
    borderWidth: 1,
    borderColor: 'rgba(251, 191, 36, 0.28)',
  },
  offlineBannerIcon: {
    width: 32,
    height: 32,
    borderRadius: 16,
    backgroundColor: 'rgba(251, 191, 36, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  offlineBannerTitle: {
    color: '#FDE68A',
    fontSize: 13,
    fontWeight: '800',
  },
  offlineBannerSub: {
    color: 'rgba(255, 255, 255, 0.74)',
    fontSize: 11.8,
    marginTop: 1,
  },
  offlineBannerAction: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 2,
    paddingHorizontal: 9,
    paddingVertical: 5,
    borderRadius: 999,
    backgroundColor: 'rgba(251, 191, 36, 0.16)',
  },
  offlineBannerActionText: {
    color: '#FDE68A',
    fontSize: 11.5,
    fontWeight: '800',
  },
  recentCardUnavailable: {
    opacity: 0.44,
  },
  controlsOffline: {
    opacity: 0.45,
  },
  offlineCardPad: {
    marginHorizontal: 14,
  },
});
