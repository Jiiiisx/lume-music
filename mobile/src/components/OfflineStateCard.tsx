import React from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { LumeTheme } from '../theme';

interface OfflineStateCardProps {
  title?: string;
  description: string;
  primaryLabel?: string;
  onPrimaryPress?: () => void;
  secondaryLabel?: string;
  onSecondaryPress?: () => void;
  compact?: boolean;
}

/**
 * Crystal Liquid-Glass empty/blocked card shown on online-only surfaces (Home Trending Charts,
 * Explore catalog, Artist/Album/Remote Playlist pages) while the device is offline.
 */
export const OfflineStateCard = React.memo(function OfflineStateCard({
  title = 'Kamu sedang offline',
  description,
  primaryLabel,
  onPrimaryPress,
  secondaryLabel,
  onSecondaryPress,
  compact = false,
}: OfflineStateCardProps) {
  return (
    <View style={[styles.card, compact && styles.cardCompact]}>
      <View style={[styles.iconWrap, compact && styles.iconWrapCompact]}>
        <Ionicons
          name="cloud-offline-outline"
          size={compact ? 26 : 32}
          color={LumeTheme.amber}
        />
      </View>

      <Text style={[styles.title, compact && styles.titleCompact]}>{title}</Text>
      <Text style={styles.desc}>{description}</Text>

      {(primaryLabel || secondaryLabel) && (
        <View style={styles.btnRow}>
          {primaryLabel && onPrimaryPress && (
            <Pressable
              onPress={onPrimaryPress}
              style={({ pressed }) => [styles.primaryBtn, pressed && styles.pressed]}
            >
              <Ionicons name="cloud-done" size={16} color={LumeTheme.inkDark} />
              <Text style={styles.primaryBtnText}>{primaryLabel}</Text>
            </Pressable>
          )}
          {secondaryLabel && onSecondaryPress && (
            <Pressable
              onPress={onSecondaryPress}
              style={({ pressed }) => [styles.secondaryBtn, pressed && styles.pressed]}
            >
              <Ionicons name="folder-outline" size={15} color="#FFFFFF" />
              <Text style={styles.secondaryBtnText}>{secondaryLabel}</Text>
            </Pressable>
          )}
        </View>
      )}
    </View>
  );
});

const styles = StyleSheet.create({
  card: {
    alignItems: 'center',
    paddingVertical: 28,
    paddingHorizontal: 22,
    borderRadius: 22,
    backgroundColor: 'rgba(255, 255, 255, 0.065)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.14)',
    gap: 10,
  },
  cardCompact: {
    paddingVertical: 22,
    paddingHorizontal: 18,
  },
  iconWrap: {
    width: 64,
    height: 64,
    borderRadius: 22,
    backgroundColor: 'rgba(251, 191, 36, 0.14)',
    borderWidth: 1,
    borderColor: 'rgba(251, 191, 36, 0.30)',
    alignItems: 'center',
    justifyContent: 'center',
    marginBottom: 4,
  },
  iconWrapCompact: {
    width: 54,
    height: 54,
    borderRadius: 18,
  },
  title: {
    color: '#FFFFFF',
    fontSize: 18,
    fontWeight: '800',
    letterSpacing: -0.3,
    textAlign: 'center',
  },
  titleCompact: {
    fontSize: 16.5,
  },
  desc: {
    color: LumeTheme.textSecondary,
    fontSize: 13.2,
    lineHeight: 19.5,
    textAlign: 'center',
    maxWidth: 300,
  },
  btnRow: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    justifyContent: 'center',
    gap: 10,
    marginTop: 8,
  },
  primaryBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 7,
    height: 40,
    paddingHorizontal: 16,
    borderRadius: 999,
    backgroundColor: '#FFFFFF',
  },
  primaryBtnText: {
    color: LumeTheme.inkDark,
    fontSize: 13.5,
    fontWeight: '800',
  },
  secondaryBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
    height: 40,
    paddingHorizontal: 15,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
  },
  secondaryBtnText: {
    color: '#FFFFFF',
    fontSize: 13,
    fontWeight: '700',
  },
  pressed: {
    opacity: 0.84,
  },
});
