import React, { useEffect, useState } from 'react';
import {
  ActivityIndicator,
  Alert,
  Image,
  LayoutChangeEvent,
  Modal,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { BlurView } from 'expo-blur';
import * as Haptics from 'expo-haptics';
import { LinearGradient } from 'expo-linear-gradient';
import { useRouter } from 'expo-router';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import Animated, {
  FadeIn,
  FadeOut,
  useAnimatedStyle,
  useSharedValue,
  withSpring,
} from 'react-native-reanimated';
import { LumeCore } from '../modules/lume-core';
import { ArtworkImage } from '../src/components/ArtworkImage';
import { SyncedLyricsView } from '../src/components/SyncedLyricsView';
import { usePlaybackProgress, usePlayer } from '../src/context/PlayerContext';
import { LumeTheme } from '../src/theme';
import { formatDurationMs, type LyricsData, trackArtistDisplay } from '../src/types';
import { optimizeArtworkUrl } from '../src/utils/artworkUrl';

const SLEEP_PRESETS = [15, 30, 45, 60];

const PlayerLyricsPanel = React.memo(function PlayerLyricsPanel({
  lyrics,
  loading,
  isPlaying,
  fadeColor,
  onSeekToMs,
  onRefreshLyrics,
}: {
  lyrics: LyricsData | null;
  loading: boolean;
  isPlaying: boolean;
  fadeColor: string;
  onSeekToMs: (ms: number) => void;
  onRefreshLyrics: () => void;
}) {
  const { positionMs, durationMs } = usePlaybackProgress();
  return (
    <SyncedLyricsView
      lyrics={lyrics}
      loading={loading}
      positionMs={positionMs}
      durationMs={durationMs}
      isPlaying={isPlaying}
      fadeColor={fadeColor}
      onSeekToMs={onSeekToMs}
      onRefreshLyrics={onRefreshLyrics}
    />
  );
});

const PlayerSeekSection = React.memo(function PlayerSeekSection({
  onSeekToMs,
}: {
  onSeekToMs: (ms: number) => void;
}) {
  const { positionMs, durationMs } = usePlaybackProgress();
  const [barWidth, setBarWidth] = useState(1);
  const [scrubMs, setScrubMs] = useState<number | null>(null);

  const displayedMs = scrubMs ?? positionMs;
  const progress = durationMs > 0 ? Math.min(1, Math.max(0, displayedMs / durationMs)) : 0;

  const panGesture = Gesture.Pan()
    .runOnJS(true)
    .minDistance(0)
    .onBegin((e) => {
      if (durationMs <= 0) return;
      const ratio = Math.min(1, Math.max(0, e.x / barWidth));
      setScrubMs(Math.round(ratio * durationMs));
    })
    .onUpdate((e) => {
      if (durationMs <= 0) return;
      const ratio = Math.min(1, Math.max(0, e.x / barWidth));
      setScrubMs(Math.round(ratio * durationMs));
    })
    .onEnd((e) => {
      if (durationMs <= 0) {
        setScrubMs(null);
        return;
      }
      const ratio = Math.min(1, Math.max(0, e.x / barWidth));
      const target = Math.round(ratio * durationMs);
      setScrubMs(null);
      onSeekToMs(target);
      Haptics.selectionAsync().catch(() => {});
    })
    .onFinalize(() => {
      setScrubMs(null);
    });

  const tapGesture = Gesture.Tap()
    .runOnJS(true)
    .onEnd((e) => {
      if (durationMs <= 0) return;
      const ratio = Math.min(1, Math.max(0, e.x / barWidth));
      onSeekToMs(Math.round(ratio * durationMs));
      Haptics.selectionAsync().catch(() => {});
    });

  const gesture = Gesture.Race(panGesture, tapGesture);
  const isScrubbing = scrubMs !== null;

  return (
    <>
      <GestureDetector gesture={gesture}>
        <View
          onLayout={(e: LayoutChangeEvent) =>
            setBarWidth(Math.max(1, e.nativeEvent.layout.width))
          }
          style={styles.seekHitArea}
        >
          <View style={[styles.seekTrack, isScrubbing && styles.seekTrackActive]}>
            <View style={[styles.seekFill, { width: `${progress * 100}%` }]} />
          </View>
          <View
            pointerEvents="none"
            style={[
              styles.seekKnob,
              isScrubbing && styles.seekKnobActive,
              { left: `${progress * 100}%` },
            ]}
          />
        </View>
      </GestureDetector>

      <View style={styles.timeRow}>
        <Text style={[styles.timeText, isScrubbing && styles.timeTextActive]}>
          {formatDurationMs(displayedMs)}
        </Text>
        <Text style={styles.timeText}>{formatDurationMs(durationMs)}</Text>
      </View>
    </>
  );
});

export default function PlayerModal() {
  const router = useRouter();
  const {
    currentTrack,
    currentStream,
    palette,
    likedUids,
    isPlaying,
    isBuffering,
    shuffle,
    shuffleMode,
    smartTrackUids,
    smartShuffleLoading,
    repeat,
    sleepTimerMode,
    sleepTimerEndMs,
    lyrics,
    lyricsLoading,
    offlineUids,
    downloadingUids,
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
    downloadOffline,
    refreshLyrics,
    ensureLyricsLoaded,
    openTrackMenu,
    isOfflineMode,
    notifyOffline,
  } = usePlayer();

  const [showLyrics, setShowLyrics] = useState(false);
  const [showSleepModal, setShowSleepModal] = useState(false);
  const [nowTick, setNowTick] = useState(() => Date.now());
  const [openingArtist, setOpeningArtist] = useState(false);

  const tabProgress = useSharedValue(0);
  const coverScale = useSharedValue(isPlaying ? 1 : 0.93);

  useEffect(() => {
    tabProgress.value = withSpring(showLyrics ? 1 : 0, {
      damping: 22,
      stiffness: 260,
      mass: 0.75,
    });
  }, [showLyrics, tabProgress]);

  // Lazy-fetch lyrics on demand when the user opens the Lyrics tab (saves data on cellular).
  useEffect(() => {
    if (showLyrics && currentTrack) {
      ensureLyricsLoaded();
    }
  }, [currentTrack, ensureLyricsLoaded, showLyrics]);

  useEffect(() => {
    coverScale.value = withSpring(isPlaying ? 1 : 0.93, {
      damping: 18,
      stiffness: 150,
      mass: 0.9,
    });
  }, [isPlaying, coverScale]);

  // Refresh sleep timer badge label once every 15s while active.
  useEffect(() => {
    if (sleepTimerMode !== 'minutes' || !sleepTimerEndMs) return;
    setNowTick(Date.now());
    const id = setInterval(() => setNowTick(Date.now()), 15_000);
    return () => clearInterval(id);
  }, [sleepTimerEndMs, sleepTimerMode]);

  const thumbStyle = useAnimatedStyle(() => ({
    transform: [{ translateX: tabProgress.value * 82 }],
  }));

  const coverAnimatedStyle = useAnimatedStyle(() => ({
    transform: [{ scale: coverScale.value }],
  }));

  if (!currentTrack) {
    return (
      <SafeAreaView style={styles.emptyRoot}>
        <Text style={styles.emptyText}>Belum ada lagu yang diputar.</Text>
        <Pressable onPress={() => router.back()} style={styles.closePill}>
          <Text style={styles.closePillText}>Kembali</Text>
        </Pressable>
      </SafeAreaView>
    );
  }

  const isLiked = likedUids.has(currentTrack.uid);
  const isOffline = offlineUids.has(currentTrack.uid);
  const isDownloading = downloadingUids.has(currentTrack.uid);
  const isSmartRecommended = smartTrackUids.has(currentTrack.uid);
  const isSmartMode = shuffleMode === 'smart';

  const sleepLabel =
    sleepTimerMode === 'end_of_track'
      ? 'Akhir lagu'
      : sleepTimerMode === 'minutes' && sleepTimerEndMs
        ? `${Math.max(1, Math.ceil((sleepTimerEndMs - nowTick) / 60_000))}m`
        : null;

  const handleOpenArtist = async () => {
    const primaryArtist = currentTrack.artists[0]?.trim();
    if (!primaryArtist || openingArtist || !LumeCore.isAvailable()) return;
    if (isOfflineMode) {
      notifyOffline('Profil artis membutuhkan koneksi internet.');
      return;
    }
    setOpeningArtist(true);
    try {
      const found = await LumeCore.resolveArtistByName(primaryArtist);
      if (found) {
        router.back();
        setTimeout(() => {
          router.push({
            pathname: '/artist/[id]',
            params: { id: found.id, source: found.source },
          });
        }, 120);
      } else {
        Alert.alert('Artis Tidak Ditemukan', `Profil untuk "${primaryArtist}" tidak ditemukan.`);
      }
    } catch {
      Alert.alert('Offline', 'Profil artis membutuhkan koneksi internet.');
    } finally {
      setOpeningArtist(false);
    }
  };

  const backdropArtUri = optimizeArtworkUrl(currentTrack.artwork_ref, { blurBackdrop: true });

  return (
    <View style={styles.root}>
      {backdropArtUri.length > 0 && (
        <Image
          source={{ uri: backdropArtUri, cache: 'force-cache' }}
          style={styles.backdropImg}
          blurRadius={70}
          resizeMode="cover"
          fadeDuration={0}
        />
      )}
      <LinearGradient
        colors={[
          palette.bg_top + '8A',
          'rgba(8, 10, 16, 0.74)',
          'rgba(7, 9, 14, 0.96)',
        ]}
        locations={[0, 0.52, 1]}
        style={StyleSheet.absoluteFill}
      />

      <SafeAreaView style={styles.safe}>
        <View style={styles.topBar}>
          <Pressable onPress={() => router.back()} style={styles.topCircleBtn} hitSlop={10}>
            <Ionicons name="chevron-down" size={22} color="#FFFFFF" />
          </Pressable>

          <View style={styles.modeSwitch}>
            <Animated.View style={[styles.modeThumb, thumbStyle]} pointerEvents="none" />
            <Pressable onPress={() => setShowLyrics(false)} style={styles.modePill}>
              <Text style={[styles.modePillText, !showLyrics && styles.modePillDark]}>
                Player
              </Text>
            </Pressable>
            <Pressable onPress={() => setShowLyrics(true)} style={styles.modePill}>
              <Text style={[styles.modePillText, showLyrics && styles.modePillDark]}>
                Lyrics
              </Text>
            </Pressable>
          </View>

          <View style={styles.topRight}>
            <Pressable
              onPress={() => router.push('/queue')}
              style={styles.topCircleBtn}
              hitSlop={8}
              accessibilityLabel="Queue"
            >
              <Ionicons name="list" size={19} color="#FFFFFF" />
            </Pressable>
            <Pressable
              onPress={() => router.push('/driving')}
              style={styles.topCircleBtn}
              hitSlop={8}
              accessibilityLabel="Driving Mode"
            >
              <Ionicons name="car-sport-outline" size={19} color="#FFFFFF" />
            </Pressable>
          </View>
        </View>

        {showLyrics ? (
          <Animated.View
            key="lyrics-view"
            entering={FadeIn.duration(220)}
            exiting={FadeOut.duration(150)}
            style={styles.lyricsContainer}
          >
            <PlayerLyricsPanel
              lyrics={lyrics}
              loading={lyricsLoading}
              isPlaying={isPlaying}
              fadeColor="rgba(9, 11, 18, 0.88)"
              onSeekToMs={(ms) => void seekToMs(ms)}
              onRefreshLyrics={() => void refreshLyrics()}
            />
          </Animated.View>
        ) : (
          <Animated.View
            key="cover-view"
            entering={FadeIn.duration(220)}
            exiting={FadeOut.duration(150)}
            style={styles.artContainer}
          >
            <Animated.View style={[styles.coverFrame, coverAnimatedStyle]}>
              <ArtworkImage
                uri={currentTrack.artwork_ref}
                style={styles.coverArt}
                fallbackStyle={styles.coverFallback}
                iconName="musical-notes"
                iconSize={76}
                iconColor="rgba(255,255,255,0.65)"
              />
            </Animated.View>
          </Animated.View>
        )}

        <View style={styles.bottomSection}>
          <View style={styles.metaRow}>
            <View style={{ flex: 1 }}>
              <View style={styles.titleRow}>
                <Text style={styles.trackTitle} numberOfLines={1}>
                  {currentTrack.title}
                </Text>
                {isSmartRecommended && (
                  <View style={styles.smartPill}>
                    <Ionicons name="sparkles" size={10} color={LumeTheme.emerald} />
                    <Text style={styles.smartPillText}>Smart</Text>
                  </View>
                )}
              </View>
              <Pressable onPress={() => void handleOpenArtist()} style={styles.artistLine}>
                {currentStream?.is_offline && (
                  <Ionicons name="checkmark-circle" size={14} color={LumeTheme.emerald} />
                )}
                <Text style={styles.trackArtist} numberOfLines={1}>
                  {trackArtistDisplay(currentTrack)}
                  {currentStream?.is_offline ? '  •  Offline' : ''}
                </Text>
                {openingArtist ? (
                  <ActivityIndicator size="small" color="rgba(255,255,255,0.6)" />
                ) : (
                  <Ionicons name="chevron-forward" size={13} color="rgba(255,255,255,0.45)" />
                )}
              </Pressable>
            </View>

            <Pressable
              onPress={() => void downloadOffline(currentTrack)}
              style={[styles.metaBtn, !isOffline && isOfflineMode && { opacity: 0.45 }]}
              hitSlop={8}
            >
              {isDownloading ? (
                <ActivityIndicator size="small" color="#FFFFFF" />
              ) : (
                <Ionicons
                  name={
                    isOffline
                      ? 'cloud-done'
                      : isOfflineMode
                        ? 'cloud-offline-outline'
                        : 'cloud-download-outline'
                  }
                  size={21}
                  color={
                    isOffline
                      ? LumeTheme.emerald
                      : isOfflineMode
                        ? LumeTheme.amber
                        : 'rgba(255,255,255,0.78)'
                  }
                />
              )}
            </Pressable>

            <Pressable
              onPress={() => void toggleLikeCurrent()}
              style={styles.metaBtn}
              hitSlop={8}
            >
              <Ionicons
                name={isLiked ? 'heart' : 'heart-outline'}
                size={23}
                color={isLiked ? LumeTheme.rose : '#FFFFFF'}
              />
            </Pressable>

            <Pressable
              onPress={() => openTrackMenu(currentTrack)}
              style={styles.metaBtn}
              hitSlop={8}
            >
              <Ionicons name="ellipsis-horizontal" size={21} color="rgba(255,255,255,0.85)" />
            </Pressable>
          </View>

          <PlayerSeekSection onSeekToMs={(ms) => void seekToMs(ms)} />

          <View style={styles.controlsRow}>
            <Pressable
              onPress={toggleShuffle}
              style={[
                styles.ctrlBtn,
                shuffle && styles.ctrlBtnActive,
                isSmartMode && styles.ctrlBtnSmart,
              ]}
              hitSlop={8}
              accessibilityLabel={
                isSmartMode ? 'Smart Shuffle On' : shuffle ? 'Shuffle On' : 'Shuffle Off'
              }
            >
              {isSmartMode && smartShuffleLoading ? (
                <ActivityIndicator size="small" color={LumeTheme.emerald} />
              ) : (
                <Ionicons
                  name="shuffle"
                  size={21}
                  color={
                    isSmartMode
                      ? LumeTheme.emerald
                      : shuffle
                        ? '#FFFFFF'
                        : 'rgba(255,255,255,0.44)'
                  }
                />
              )}
              {isSmartMode && (
                <View style={styles.smartSparkleBadge}>
                  <Ionicons name="sparkles" size={9} color={LumeTheme.inkDark} />
                </View>
              )}
              {shuffle && (
                <View style={[styles.activeDot, isSmartMode && styles.activeDotSmart]} />
              )}
            </Pressable>

            <Pressable
              onPress={() => void previousTrack()}
              style={styles.ctrlBtn}
              hitSlop={8}
            >
              <Ionicons name="play-skip-back" size={32} color="#FFFFFF" />
            </Pressable>

            <Pressable
              onPress={togglePlayPause}
              style={({ pressed }) => [styles.playCircle, pressed && styles.playPressed]}
            >
              {isBuffering ? (
                <ActivityIndicator size="large" color={LumeTheme.inkDark} />
              ) : (
                <Ionicons
                  name={isPlaying ? 'pause' : 'play'}
                  size={34}
                  color={LumeTheme.inkDark}
                  style={!isPlaying ? { marginLeft: 3 } : undefined}
                />
              )}
            </Pressable>

            <Pressable
              onPress={() => void nextTrack()}
              style={styles.ctrlBtn}
              hitSlop={8}
            >
              <Ionicons name="play-skip-forward" size={32} color="#FFFFFF" />
            </Pressable>

            <Pressable
              onPress={cycleRepeat}
              style={[styles.ctrlBtn, repeat !== 'off' && styles.ctrlBtnActive]}
              hitSlop={8}
              accessibilityLabel={`Repeat ${repeat}`}
            >
              <Ionicons
                name="repeat"
                size={21}
                color={repeat !== 'off' ? '#FFFFFF' : 'rgba(255,255,255,0.44)'}
              />
              {repeat === 'one' && (
                <View style={styles.repeatOneBadge}>
                  <Text style={styles.repeatOne}>1</Text>
                </View>
              )}
              {repeat !== 'off' && <View style={styles.activeDot} />}
            </Pressable>
          </View>

          {/* Compact iOS Utility Row: AirPlay / Bluetooth Output + Sleep Timer */}
          <View style={styles.utilityRow}>
            <Pressable
              onPress={() => LumeCore.showAudioRoutePicker()}
              style={styles.utilityPill}
              hitSlop={6}
            >
              <Ionicons name="radio-outline" size={15} color="rgba(255,255,255,0.85)" />
              <Text style={styles.utilityText}>Output Audio</Text>
            </Pressable>

            <Pressable
              onPress={() => setShowSleepModal(true)}
              style={[styles.utilityPill, sleepLabel !== null && styles.utilityPillActive]}
              hitSlop={6}
            >
              <Ionicons
                name={sleepLabel ? 'moon' : 'moon-outline'}
                size={14}
                color={sleepLabel ? LumeTheme.inkDark : 'rgba(255,255,255,0.85)'}
              />
              <Text style={[styles.utilityText, sleepLabel !== null && styles.utilityTextActive]}>
                {sleepLabel ? `Timer: ${sleepLabel}` : 'Sleep Timer'}
              </Text>
            </Pressable>
          </View>
        </View>
      </SafeAreaView>

      {/* Sleep Timer Bottom Sheet Modal */}
      <Modal
        visible={showSleepModal}
        transparent
        animationType="slide"
        onRequestClose={() => setShowSleepModal(false)}
      >
        <Pressable style={styles.modalBackdrop} onPress={() => setShowSleepModal(false)}>
          <Pressable onPress={(e) => e.stopPropagation()}>
            <BlurView intensity={80} tint="dark" style={styles.modalSheet}>
              <View style={styles.modalHandle} />
              <Text style={styles.modalTitle}>Sleep Timer</Text>
              <Text style={styles.modalSub}>
                Hentikan musik otomatis saat kamu tertidur.
              </Text>

              <View style={styles.timerGrid}>
                {SLEEP_PRESETS.map((min) => (
                  <Pressable
                    key={min}
                    onPress={() => {
                      setSleepTimerMinutes(min);
                      setShowSleepModal(false);
                    }}
                    style={styles.timerPresetBtn}
                  >
                    <Text style={styles.timerPresetText}>{min} menit</Text>
                  </Pressable>
                ))}
              </View>

              <Pressable
                onPress={() => {
                  setSleepTimerEndOfTrack();
                  setShowSleepModal(false);
                }}
                style={[
                  styles.timerWideBtn,
                  sleepTimerMode === 'end_of_track' && styles.timerWideBtnActive,
                ]}
              >
                <Ionicons
                  name="musical-note-outline"
                  size={18}
                  color={sleepTimerMode === 'end_of_track' ? LumeTheme.inkDark : '#FFFFFF'}
                />
                <Text
                  style={[
                    styles.timerWideText,
                    sleepTimerMode === 'end_of_track' && styles.timerWideTextActive,
                  ]}
                >
                  Berhenti di Akhir Lagu Ini
                </Text>
              </Pressable>

              {sleepTimerMode !== 'off' && (
                <Pressable
                  onPress={() => {
                    cancelSleepTimer();
                    setShowSleepModal(false);
                  }}
                  style={styles.timerCancelBtn}
                >
                  <Text style={styles.timerCancelText}>Matikan Sleep Timer</Text>
                </Pressable>
              )}
            </BlurView>
          </Pressable>
        </Pressable>
      </Modal>
    </View>
  );
}

const styles = StyleSheet.create({
  root: {
    flex: 1,
    backgroundColor: LumeTheme.bg,
  },
  backdropImg: {
    position: 'absolute',
    top: 0,
    right: 0,
    bottom: 0,
    left: 0,
    opacity: 0.62,
    transform: [{ scale: 1.18 }],
  },
  safe: {
    flex: 1,
    justifyContent: 'space-between',
  },
  emptyRoot: {
    flex: 1,
    backgroundColor: LumeTheme.bg,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 16,
  },
  emptyText: {
    color: LumeTheme.textSecondary,
    fontSize: 16,
  },
  closePill: {
    backgroundColor: '#FFFFFF',
    paddingHorizontal: 22,
    paddingVertical: 10,
    borderRadius: 999,
  },
  closePillText: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  topBar: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: 16,
    paddingVertical: 8,
  },
  topRight: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
  },
  topCircleBtn: {
    width: 36,
    height: 36,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.11)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  modeSwitch: {
    position: 'relative',
    flexDirection: 'row',
    backgroundColor: 'rgba(255, 255, 255, 0.11)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    borderRadius: 999,
    padding: 3,
    width: 170,
  },
  modeThumb: {
    position: 'absolute',
    top: 3,
    left: 3,
    width: 82,
    bottom: 3,
    borderRadius: 999,
    backgroundColor: '#FFFFFF',
  },
  modePill: {
    width: 82,
    paddingVertical: 6,
    borderRadius: 999,
    alignItems: 'center',
    justifyContent: 'center',
  },
  modePillText: {
    color: 'rgba(255, 255, 255, 0.82)',
    fontWeight: '700',
    fontSize: 13,
  },
  modePillDark: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  artContainer: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: 26,
  },
  coverFrame: {
    width: '100%',
    maxWidth: 336,
    aspectRatio: 1,
    borderRadius: 26,
    shadowColor: '#000000',
    shadowOpacity: 0.55,
    shadowRadius: 28,
    shadowOffset: { width: 0, height: 14 },
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
    overflow: 'hidden',
  },
  coverArt: {
    width: '100%',
    height: '100%',
  },
  coverFallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.08)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  lyricsContainer: {
    flex: 1,
  },
  bottomSection: {
    paddingHorizontal: 24,
    paddingBottom: 14,
  },
  metaRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 2,
    marginBottom: 12,
  },
  trackTitle: {
    color: '#FFFFFF',
    fontSize: 22,
    fontWeight: '800',
    letterSpacing: -0.3,
    flexShrink: 1,
  },
  artistLine: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    marginTop: 4,
  },
  trackArtist: {
    color: LumeTheme.textSecondary,
    fontSize: 15,
    flexShrink: 1,
  },
  metaBtn: {
    width: 34,
    height: 38,
    alignItems: 'center',
    justifyContent: 'center',
  },
  seekHitArea: {
    position: 'relative',
    justifyContent: 'center',
    height: 28,
  },
  seekTrack: {
    height: 5,
    borderRadius: 3,
    backgroundColor: 'rgba(255, 255, 255, 0.22)',
    overflow: 'hidden',
  },
  seekTrackActive: {
    height: 7,
    borderRadius: 4,
  },
  seekFill: {
    height: '100%',
    borderRadius: 4,
    backgroundColor: '#FFFFFF',
  },
  seekKnob: {
    position: 'absolute',
    width: 11,
    height: 11,
    borderRadius: 5.5,
    marginLeft: -5.5,
    backgroundColor: '#FFFFFF',
    shadowColor: '#000000',
    shadowOpacity: 0.45,
    shadowRadius: 4,
    shadowOffset: { width: 0, height: 1 },
  },
  seekKnobActive: {
    width: 16,
    height: 16,
    borderRadius: 8,
    marginLeft: -8,
  },
  timeRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    marginBottom: 14,
  },
  timeText: {
    color: LumeTheme.textSecondary,
    fontSize: 12,
    fontVariant: ['tabular-nums'],
  },
  timeTextActive: {
    color: '#FFFFFF',
    fontWeight: '700',
  },
  controlsRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
  },
  ctrlBtn: {
    width: 46,
    height: 46,
    borderRadius: 23,
    alignItems: 'center',
    justifyContent: 'center',
  },
  ctrlBtnActive: {
    backgroundColor: 'rgba(255, 255, 255, 0.18)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.28)',
  },
  ctrlBtnSmart: {
    backgroundColor: 'rgba(16, 185, 129, 0.18)',
    borderColor: 'rgba(16, 185, 129, 0.48)',
  },
  titleRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
  },
  smartPill: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 3,
    paddingHorizontal: 7,
    paddingVertical: 2,
    borderRadius: 999,
    backgroundColor: 'rgba(16, 185, 129, 0.18)',
    borderWidth: 1,
    borderColor: 'rgba(16, 185, 129, 0.42)',
  },
  smartPillText: {
    color: '#6EE7B7',
    fontSize: 10,
    fontWeight: '800',
    letterSpacing: 0.3,
  },
  smartSparkleBadge: {
    position: 'absolute',
    top: 4,
    right: 5,
    width: 15,
    height: 15,
    borderRadius: 7.5,
    backgroundColor: LumeTheme.emerald,
    alignItems: 'center',
    justifyContent: 'center',
  },
  activeDotSmart: {
    backgroundColor: LumeTheme.emerald,
  },
  playCircle: {
    width: 70,
    height: 70,
    borderRadius: 35,
    backgroundColor: '#FFFFFF',
    alignItems: 'center',
    justifyContent: 'center',
    shadowColor: '#000000',
    shadowOpacity: 0.35,
    shadowRadius: 14,
    shadowOffset: { width: 0, height: 6 },
  },
  playPressed: {
    transform: [{ scale: 0.94 }],
  },
  activeDot: {
    position: 'absolute',
    bottom: 5,
    width: 4,
    height: 4,
    borderRadius: 2,
    backgroundColor: '#FFFFFF',
  },
  repeatOneBadge: {
    position: 'absolute',
    top: 5,
    right: 6,
    minWidth: 14,
    height: 14,
    borderRadius: 7,
    backgroundColor: '#FFFFFF',
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: 2,
  },
  repeatOne: {
    color: LumeTheme.inkDark,
    fontSize: 9,
    fontWeight: '900',
  },
  utilityRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    gap: 10,
    marginTop: 16,
  },
  utilityPill: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 6,
    height: 36,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.09)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.14)',
  },
  utilityPillActive: {
    backgroundColor: '#FFFFFF',
    borderColor: '#FFFFFF',
  },
  utilityText: {
    color: 'rgba(255, 255, 255, 0.85)',
    fontSize: 12.5,
    fontWeight: '700',
  },
  utilityTextActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  modalBackdrop: {
    flex: 1,
    backgroundColor: 'rgba(0, 0, 0, 0.62)',
    justifyContent: 'flex-end',
  },
  modalSheet: {
    backgroundColor: 'rgba(16, 20, 30, 0.92)',
    borderTopLeftRadius: 26,
    borderTopRightRadius: 26,
    paddingHorizontal: 20,
    paddingTop: 10,
    paddingBottom: 38,
    borderTopWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
    overflow: 'hidden',
    gap: 12,
  },
  modalHandle: {
    width: 40,
    height: 4,
    borderRadius: 2,
    backgroundColor: 'rgba(255, 255, 255, 0.24)',
    alignSelf: 'center',
    marginBottom: 4,
  },
  modalTitle: {
    color: '#FFFFFF',
    fontSize: 19,
    fontWeight: '800',
  },
  modalSub: {
    color: LumeTheme.textSecondary,
    fontSize: 13,
    marginTop: -4,
  },
  timerGrid: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    gap: 10,
  },
  timerPresetBtn: {
    width: '48%',
    height: 46,
    borderRadius: 14,
    backgroundColor: 'rgba(255, 255, 255, 0.09)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  timerPresetText: {
    color: '#FFFFFF',
    fontSize: 14.5,
    fontWeight: '700',
  },
  timerWideBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 8,
    height: 46,
    borderRadius: 14,
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
  },
  timerWideBtnActive: {
    backgroundColor: '#FFFFFF',
    borderColor: '#FFFFFF',
  },
  timerWideText: {
    color: '#FFFFFF',
    fontSize: 14,
    fontWeight: '700',
  },
  timerWideTextActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  timerCancelBtn: {
    height: 44,
    borderRadius: 999,
    backgroundColor: 'rgba(244, 63, 94, 0.18)',
    borderWidth: 1,
    borderColor: 'rgba(244, 63, 94, 0.35)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  timerCancelText: {
    color: '#FECDD3',
    fontSize: 14,
    fontWeight: '700',
  },
});
