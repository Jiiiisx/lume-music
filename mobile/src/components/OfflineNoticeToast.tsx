import React from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { BlurView } from 'expo-blur';
import Animated, { FadeInUp, FadeOutUp } from 'react-native-reanimated';
import { usePlayer } from '../context/PlayerContext';
import { LumeTheme } from '../theme';

/**
 * Global Liquid-Glass floating banner displayed whenever the user attempts an online-only
 * action (playing an undownloaded song, downloading, exploring online catalogs, etc.)
 * while the iPhone is offline or Manual Offline Mode is enabled.
 */
export function OfflineNoticeToast() {
  const insets = useSafeAreaInsets();
  const { offlineNotice, clearOfflineNotice } = usePlayer();

  if (!offlineNotice) return null;

  return (
    <View
      pointerEvents="box-none"
      style={[styles.host, { top: Math.max(insets.top + 8, 16) }]}
    >
      <Animated.View
        key={offlineNotice.id}
        entering={FadeInUp.duration(220)}
        exiting={FadeOutUp.duration(180)}
        style={styles.cardWrap}
      >
        <Pressable onPress={clearOfflineNotice} style={styles.pressable}>
          <BlurView intensity={80} tint="dark" style={styles.blur}>
            <View style={styles.tint}>
              <View style={styles.iconCircle}>
                <Ionicons name="cloud-offline" size={16} color={LumeTheme.amber} />
              </View>
              <View style={styles.textWrap}>
                <Text style={styles.title} numberOfLines={1}>
                  Kamu sedang offline
                </Text>
                <Text style={styles.body} numberOfLines={2}>
                  {offlineNotice.message}
                </Text>
              </View>
              <Ionicons name="close" size={16} color="rgba(255,255,255,0.55)" />
            </View>
          </BlurView>
        </Pressable>
      </Animated.View>
    </View>
  );
}

const styles = StyleSheet.create({
  host: {
    position: 'absolute',
    left: 14,
    right: 14,
    zIndex: 9999,
    alignItems: 'center',
  },
  cardWrap: {
    width: '100%',
    maxWidth: 440,
    borderRadius: 18,
    overflow: 'hidden',
    borderWidth: 1,
    borderColor: 'rgba(251, 191, 36, 0.34)',
    shadowColor: '#000000',
    shadowOpacity: 0.45,
    shadowRadius: 16,
    shadowOffset: { width: 0, height: 8 },
  },
  pressable: {
    width: '100%',
  },
  blur: {
    overflow: 'hidden',
  },
  tint: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 11,
    paddingHorizontal: 13,
    paddingVertical: 11,
    backgroundColor: 'rgba(18, 20, 30, 0.80)',
  },
  iconCircle: {
    width: 32,
    height: 32,
    borderRadius: 16,
    backgroundColor: 'rgba(251, 191, 36, 0.16)',
    borderWidth: 1,
    borderColor: 'rgba(251, 191, 36, 0.34)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  textWrap: {
    flex: 1,
    gap: 1.5,
  },
  title: {
    color: '#FDE68A',
    fontSize: 13,
    fontWeight: '800',
    letterSpacing: -0.1,
  },
  body: {
    color: 'rgba(255, 255, 255, 0.88)',
    fontSize: 12.2,
    lineHeight: 16.5,
    fontWeight: '500',
  },
});
