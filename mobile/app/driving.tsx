import React, { useEffect } from 'react';
import {
  ActivityIndicator,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import * as Haptics from 'expo-haptics';
import { useRouter } from 'expo-router';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import { LumeCore } from '../modules/lume-core';
import { AmbientBackdrop } from '../src/components/AmbientBackdrop';
import { ArtworkImage } from '../src/components/ArtworkImage';
import { usePlaybackProgress, usePlayer } from '../src/context/PlayerContext';
import { LumeTheme } from '../src/theme';
import { formatDurationMs, isTrackPlayableOffline, trackArtistDisplay } from '../src/types';

const DrivingProgressBar = React.memo(function DrivingProgressBar() {
  const { positionMs, durationMs } = usePlaybackProgress();
  const progress = durationMs > 0 ? Math.min(1, Math.max(0, positionMs / durationMs)) : 0;
  return (
    <>
      <View style={styles.progressTrack}>
        <View style={[styles.progressFill, { width: `${progress * 100}%` }]} />
      </View>
      <Text style={styles.timeText}>
        {formatDurationMs(positionMs)} / {formatDurationMs(durationMs)}
      </Text>
    </>
  );
});

/**
 * Driving-first Liquid Glass screen: keeps the iPhone screen awake while open,
 * provides giant high-contrast touch targets, full-screen swipe left/right,
 * native Bluetooth/AirPlay output picker, and Next-Up preview.
 */
export default function DrivingModeScreen() {
  const router = useRouter();
  const {
    currentTrack,
    currentStream,
    queue,
    queueIndex,
    likedUids,
    offlineUids,
    isOfflineMode,
    isPlaying,
    isBuffering,
    shuffle,
    shuffleMode,
    smartTrackUids,
    smartShuffleLoading,
    repeat,
    sleepTimerMode,
    togglePlayPause,
    nextTrack,
    previousTrack,
    toggleShuffle,
    cycleRepeat,
    toggleLikeCurrent,
  } = usePlayer();

  // Keep iPhone screen awake while Driving Mode is open (auto-restores on exit).
  useEffect(() => {
    LumeCore.setKeepScreenAwake(true);
    return () => {
      LumeCore.setKeepScreenAwake(false);
    };
  }, []);

  const isLiked = currentTrack ? likedUids.has(currentTrack.uid) : false;
  const isSmartMode = shuffleMode === 'smart';
  const nextUpTrack = (() => {
    if (queue.length <= 1) return null;
    for (let offset = 1; offset < queue.length; offset++) {
      const idx = queueIndex + offset;
      const wrapped = idx < queue.length ? idx : repeat === 'all' ? idx - queue.length : -1;
      if (wrapped < 0) break;
      const cand = queue[wrapped];
      if (!isOfflineMode || isTrackPlayableOffline(cand, offlineUids)) {
        return cand;
      }
    }
    return null;
  })();

  const swipeGesture = Gesture.Pan()
    .runOnJS(true)
    .activeOffsetX([-40, 40])
    .onEnd((e) => {
      if (e.translationX < -60) {
        Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
        void nextTrack();
      } else if (e.translationX > 60) {
        Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
        void previousTrack();
      }
    });

  return (
    <AmbientBackdrop>
      <GestureDetector gesture={swipeGesture}>
        <SafeAreaView style={styles.root}>
          <View style={styles.header}>
            <View style={styles.badge}>
              <Ionicons name="car-sport" size={16} color={LumeTheme.emerald} />
              <Text style={styles.badgeText}>
                {currentStream?.is_offline ? 'DRIVE • OFFLINE' : 'DRIVE MODE'}
              </Text>
              {sleepTimerMode !== 'off' && (
                <Ionicons name="moon" size={13} color="#FFFFFF" style={{ marginLeft: 2 }} />
              )}
            </View>

            <View style={styles.headerRight}>
              <Pressable
                onPress={() => LumeCore.showAudioRoutePicker()}
                style={styles.routeBtn}
                hitSlop={10}
                accessibilityLabel="Output Audio"
              >
                <Ionicons name="radio-outline" size={20} color="#FFFFFF" />
              </Pressable>

              <Pressable
                onPress={() => router.back()}
                style={styles.exitBtn}
                hitSlop={12}
              >
                <Ionicons name="close" size={22} color="#FFFFFF" />
                <Text style={styles.exitText}>Keluar</Text>
              </Pressable>
            </View>
          </View>

          <View style={styles.center}>
            <ArtworkImage
              uri={currentTrack?.artwork_ref}
              style={styles.art}
              fallbackStyle={styles.artFallback}
              iconName="musical-notes"
              iconSize={64}
              iconColor="rgba(255,255,255,0.65)"
            />

            <Text style={styles.title} numberOfLines={2}>
              {currentTrack?.title ?? 'Pilih lagu untuk mulai berkendara'}
            </Text>
            <Text style={styles.artist} numberOfLines={1}>
              {currentTrack
                ? trackArtistDisplay(currentTrack)
                : 'Swipe kiri/kanan untuk ganti lagu'}
            </Text>

            <DrivingProgressBar />
          </View>

          <View style={styles.bottomWrap}>
            <View style={styles.controls}>
              <Pressable
                onPress={() => {
                  Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
                  void previousTrack();
                }}
                style={({ pressed }) => [styles.sideBtn, pressed && styles.pressed]}
                accessibilityLabel="Lagu Sebelumnya"
              >
                <Ionicons name="play-skip-back" size={42} color="#FFFFFF" />
              </Pressable>

              <Pressable
                onPress={togglePlayPause}
                style={({ pressed }) => [styles.giantPlayBtn, pressed && styles.pressed]}
                accessibilityLabel={isPlaying ? 'Pause' : 'Play'}
              >
                {isBuffering ? (
                  <ActivityIndicator size="large" color={LumeTheme.inkDark} />
                ) : (
                  <Ionicons
                    name={isPlaying ? 'pause' : 'play'}
                    size={52}
                    color={LumeTheme.inkDark}
                    style={!isPlaying ? { marginLeft: 4 } : undefined}
                  />
                )}
              </Pressable>

              <Pressable
                onPress={() => {
                  Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
                  void nextTrack();
                }}
                style={({ pressed }) => [styles.sideBtn, pressed && styles.pressed]}
                accessibilityLabel="Lagu Berikutnya"
              >
                <Ionicons name="play-skip-forward" size={42} color="#FFFFFF" />
              </Pressable>
            </View>

            <View style={styles.quickActionsRow}>
              <Pressable
                onPress={toggleShuffle}
                style={[
                  styles.quickBtn,
                  shuffle && styles.quickBtnActive,
                  isSmartMode && styles.quickBtnSmart,
                ]}
              >
                {isSmartMode && smartShuffleLoading ? (
                  <ActivityIndicator size="small" color={LumeTheme.inkDark} />
                ) : (
                  <Ionicons
                    name={isSmartMode ? 'sparkles' : 'shuffle'}
                    size={20}
                    color={shuffle ? LumeTheme.inkDark : '#FFFFFF'}
                  />
                )}
                <Text style={[styles.quickBtnText, shuffle && styles.quickBtnTextActive]}>
                  {isSmartMode ? 'Smart' : 'Acak'}
                </Text>
              </Pressable>

              <Pressable
                onPress={cycleRepeat}
                style={[styles.quickBtn, repeat !== 'off' && styles.quickBtnActive]}
              >
                <Ionicons
                  name="repeat"
                  size={20}
                  color={repeat !== 'off' ? LumeTheme.inkDark : '#FFFFFF'}
                />
                <Text style={[styles.quickBtnText, repeat !== 'off' && styles.quickBtnTextActive]}>
                  {repeat === 'one' ? 'Ulang 1' : repeat === 'all' ? 'Ulang' : 'Mati'}
                </Text>
              </Pressable>

              {currentTrack && (
                <Pressable
                  onPress={() => void toggleLikeCurrent()}
                  style={[styles.quickBtn, isLiked && styles.likeActiveBtn]}
                >
                  <Ionicons
                    name={isLiked ? 'heart' : 'heart-outline'}
                    size={20}
                    color={isLiked ? LumeTheme.rose : '#FFFFFF'}
                  />
                  <Text style={styles.quickBtnText}>{isLiked ? 'Disukai' : 'Suka'}</Text>
                </Pressable>
              )}
            </View>

            {nextUpTrack && (
              <View style={styles.nextUpCard}>
                <Text style={styles.nextUpLabel}>
                  {smartTrackUids.has(nextUpTrack.uid)
                    ? 'BERIKUTNYA • ✨ SMART SHUFFLE'
                    : 'BERIKUTNYA'}
                </Text>
                <Text style={styles.nextUpTitle} numberOfLines={1}>
                  {nextUpTrack.title} • {trackArtistDisplay(nextUpTrack)}
                </Text>
              </View>
            )}
          </View>
        </SafeAreaView>
      </GestureDetector>
    </AmbientBackdrop>
  );
}

const styles = StyleSheet.create({
  root: {
    flex: 1,
    paddingHorizontal: 20,
    justifyContent: 'space-between',
    paddingBottom: 16,
  },
  header: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingTop: 8,
  },
  headerRight: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
  },
  badge: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 7,
    backgroundColor: 'rgba(16, 185, 129, 0.16)',
    borderWidth: 1,
    borderColor: 'rgba(16, 185, 129, 0.42)',
    paddingHorizontal: 13,
    paddingVertical: 8,
    borderRadius: 999,
  },
  badgeText: {
    color: '#6EE7B7',
    fontWeight: '800',
    fontSize: 12,
    letterSpacing: 0.7,
  },
  routeBtn: {
    width: 40,
    height: 40,
    borderRadius: 20,
    backgroundColor: 'rgba(255, 255, 255, 0.12)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  exitBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    backgroundColor: 'rgba(255, 255, 255, 0.12)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
    paddingHorizontal: 13,
    height: 40,
    borderRadius: 999,
  },
  exitText: {
    color: '#FFFFFF',
    fontWeight: '700',
    fontSize: 14,
  },
  center: {
    alignItems: 'center',
    gap: 10,
  },
  art: {
    width: 164,
    height: 164,
    borderRadius: 24,
    marginBottom: 4,
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.20)',
  },
  artFallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  title: {
    color: '#FFFFFF',
    fontSize: 26,
    fontWeight: '900',
    textAlign: 'center',
    letterSpacing: -0.4,
  },
  artist: {
    color: LumeTheme.textSecondary,
    fontSize: 18,
    fontWeight: '600',
    textAlign: 'center',
  },
  progressTrack: {
    width: '100%',
    height: 7,
    borderRadius: 4,
    backgroundColor: 'rgba(255, 255, 255, 0.18)',
    overflow: 'hidden',
    marginTop: 8,
  },
  progressFill: {
    height: 7,
    backgroundColor: '#FFFFFF',
  },
  timeText: {
    color: LumeTheme.textSecondary,
    fontSize: 13.5,
    fontWeight: '600',
    fontVariant: ['tabular-nums'],
  },
  bottomWrap: {
    gap: 14,
  },
  controls: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: 14,
  },
  sideBtn: {
    flex: 1,
    height: 98,
    borderRadius: 26,
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  giantPlayBtn: {
    width: 114,
    height: 114,
    borderRadius: 57,
    backgroundColor: '#FFFFFF',
    alignItems: 'center',
    justifyContent: 'center',
    shadowColor: '#000000',
    shadowOpacity: 0.4,
    shadowRadius: 16,
    shadowOffset: { width: 0, height: 6 },
  },
  pressed: {
    opacity: 0.84,
    transform: [{ scale: 0.96 }],
  },
  quickActionsRow: {
    flexDirection: 'row',
    gap: 10,
  },
  quickBtn: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 6,
    height: 48,
    borderRadius: 16,
    backgroundColor: 'rgba(255, 255, 255, 0.09)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.15)',
  },
  quickBtnActive: {
    backgroundColor: '#FFFFFF',
    borderColor: '#FFFFFF',
  },
  quickBtnSmart: {
    backgroundColor: LumeTheme.emerald,
    borderColor: LumeTheme.emerald,
  },
  likeActiveBtn: {
    backgroundColor: 'rgba(244, 63, 94, 0.18)',
    borderColor: 'rgba(244, 63, 94, 0.36)',
  },
  quickBtnText: {
    color: '#FFFFFF',
    fontSize: 13.5,
    fontWeight: '700',
  },
  quickBtnTextActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  nextUpCard: {
    paddingHorizontal: 14,
    paddingVertical: 10,
    borderRadius: 14,
    backgroundColor: 'rgba(255, 255, 255, 0.07)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.12)',
    gap: 2,
  },
  nextUpLabel: {
    color: LumeTheme.textMuted,
    fontSize: 10,
    fontWeight: '800',
    letterSpacing: 1,
  },
  nextUpTitle: {
    color: '#FFFFFF',
    fontSize: 13.5,
    fontWeight: '600',
  },
});
