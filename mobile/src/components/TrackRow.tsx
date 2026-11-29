import React from 'react';
import { ActivityIndicator, Pressable, StyleSheet, Text, View } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { usePlayer } from '../context/PlayerContext';
import { LumeTheme } from '../theme';
import {
  formatDurationMs,
  isTrackPlayableOffline,
  type Track,
  trackArtistDisplay,
  trackSourceBadge,
} from '../types';
import { ArtworkImage } from './ArtworkImage';

interface TrackRowProps {
  track: Track;
  rank?: number;
  isActive?: boolean;
  isOffline?: boolean;
  isDownloading?: boolean;
  onPress: () => void;
  onDownloadPress?: () => void;
  onDeleteOfflinePress?: () => void;
  onLikePress?: () => void;
  onMorePress?: () => void;
}

export const TrackRow = React.memo(function TrackRow({
  track,
  rank,
  isActive,
  isOffline,
  isDownloading,
  onPress,
  onDownloadPress,
  onDeleteOfflinePress,
  onLikePress,
  onMorePress,
}: TrackRowProps) {
  const { likedUids, offlineUids, isOfflineMode, openTrackMenu, notifyOffline } = usePlayer();
  const badge = trackSourceBadge(track);
  const liked = likedUids.has(track.uid);
  const rankLabel = rank !== undefined ? String(rank).padStart(2, '0') : null;
  const locallyAvailable = Boolean(isOffline) || isTrackPlayableOffline(track, offlineUids);
  const unavailableOffline = isOfflineMode && !locallyAvailable;

  return (
    <Pressable
      onPress={() => {
        if (unavailableOffline) {
          notifyOffline(
            `"${track.title}" belum diunduh offline. Pilih lagu bertanda centang hijau atau hubungkan internet.`
          );
          return;
        }
        onPress();
      }}
      style={({ pressed }) => [
        styles.row,
        isActive && styles.activeRow,
        pressed && !isActive && !unavailableOffline && styles.pressedRow,
      ]}
    >
      {rankLabel !== null && (
        <Text
          style={[
            styles.rank,
            isActive && styles.rankActive,
            unavailableOffline && styles.dimmed,
          ]}
        >
          {rankLabel}
        </Text>
      )}

      <View style={[styles.artWrap, unavailableOffline && styles.dimmed]}>
        <ArtworkImage
          uri={track.artwork_ref}
          style={styles.art}
          iconName="musical-note"
          iconSize={18}
          iconColor="rgba(255,255,255,0.75)"
        />
        {isActive && (
          <View style={styles.playingOverlay}>
            <Ionicons name="musical-notes" size={16} color="#FFFFFF" />
          </View>
        )}
      </View>

      <View style={[styles.info, unavailableOffline && styles.dimmed]}>
        <Text style={[styles.title, isActive && styles.titleActive]} numberOfLines={1}>
          {track.title}
        </Text>
        <View style={styles.subRow}>
          <View
            style={[
              styles.badge,
              badge === 'SP'
                ? styles.badgeSpotify
                : badge === 'YTM'
                  ? styles.badgeYtm
                  : styles.badgeLocal,
            ]}
          >
            <Text style={styles.badgeText}>{badge}</Text>
          </View>
          {isOffline && (
            <Ionicons name="checkmark-circle" size={13} color={LumeTheme.emerald} />
          )}
          {unavailableOffline && (
            <Ionicons name="cloud-offline-outline" size={12.5} color={LumeTheme.amber} />
          )}
          <Text style={styles.artist} numberOfLines={1}>
            {trackArtistDisplay(track)}
          </Text>
          {track.duration_ms > 0 && (
            <Text style={styles.duration}>
              {formatDurationMs(track.duration_ms)}
            </Text>
          )}
        </View>
      </View>

      <View style={styles.actions}>
        {onLikePress && (
          <Pressable
            onPress={(e) => {
              e.stopPropagation();
              onLikePress();
            }}
            hitSlop={6}
            style={styles.actionBtn}
          >
            <Ionicons
              name={liked ? 'heart' : 'heart-outline'}
              size={17}
              color={liked ? LumeTheme.rose : 'rgba(255,255,255,0.58)'}
            />
          </Pressable>
        )}

        {onDeleteOfflinePress && isOffline ? (
          <Pressable
            onPress={(e) => {
              e.stopPropagation();
              onDeleteOfflinePress();
            }}
            hitSlop={6}
            style={styles.actionBtn}
          >
            <Ionicons name="trash-outline" size={17} color={LumeTheme.rose} />
          </Pressable>
        ) : (
          onDownloadPress &&
          (!isOffline || isDownloading) && (
            <Pressable
              onPress={(e) => {
                e.stopPropagation();
                if (isOfflineMode) {
                  notifyOffline('Hubungkan internet untuk mengunduh lagu ke penyimpanan offline.');
                  return;
                }
                onDownloadPress();
              }}
              hitSlop={6}
              style={[styles.actionBtn, isOfflineMode && styles.dimmed]}
            >
              {isDownloading ? (
                <ActivityIndicator size="small" color="#FFFFFF" />
              ) : (
                <Ionicons
                  name={isOfflineMode ? 'cloud-offline-outline' : 'cloud-download-outline'}
                  size={17}
                  color={isOfflineMode ? LumeTheme.amber : 'rgba(255,255,255,0.58)'}
                />
              )}
            </Pressable>
          )
        )}

        <Pressable
          onPress={(e) => {
            e.stopPropagation();
            if (onMorePress) {
              onMorePress();
            } else {
              openTrackMenu(track);
            }
          }}
          hitSlop={6}
          style={styles.actionBtn}
          accessibilityLabel="More options"
        >
          <Ionicons name="ellipsis-horizontal" size={17} color="rgba(255,255,255,0.58)" />
        </Pressable>
      </View>
    </Pressable>
  );
});

const styles = StyleSheet.create({
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    paddingVertical: 9,
    paddingHorizontal: 10,
    borderRadius: 14,
    gap: 10,
    borderWidth: 1,
    borderColor: 'transparent',
  },
  activeRow: {
    backgroundColor: 'rgba(255, 255, 255, 0.12)',
    borderColor: 'rgba(255, 255, 255, 0.22)',
  },
  pressedRow: {
    backgroundColor: 'rgba(255, 255, 255, 0.06)',
  },
  dimmed: {
    opacity: 0.40,
  },
  rank: {
    width: 22,
    color: LumeTheme.textMuted,
    fontSize: 12,
    fontWeight: '700',
    fontVariant: ['tabular-nums'],
    textAlign: 'center',
  },
  rankActive: {
    color: '#FFFFFF',
  },
  artWrap: {
    position: 'relative',
  },
  art: {
    width: 46,
    height: 46,
    borderRadius: 10,
  },
  artFallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  playingOverlay: {
    position: 'absolute',
    top: 0,
    right: 0,
    bottom: 0,
    left: 0,
    borderRadius: 10,
    backgroundColor: 'rgba(8, 10, 16, 0.56)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  info: {
    flex: 1,
  },
  title: {
    color: LumeTheme.textPrimary,
    fontSize: 14.5,
    fontWeight: '600',
    letterSpacing: -0.1,
  },
  titleActive: {
    color: '#FFFFFF',
    fontWeight: '700',
  },
  subRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    marginTop: 3.5,
  },
  badge: {
    paddingHorizontal: 5,
    paddingVertical: 1,
    borderRadius: 5,
  },
  badgeSpotify: {
    backgroundColor: 'rgba(29, 185, 84, 0.22)',
  },
  badgeYtm: {
    backgroundColor: 'rgba(255, 255, 255, 0.13)',
  },
  badgeLocal: {
    backgroundColor: 'rgba(148, 163, 184, 0.22)',
  },
  badgeText: {
    color: '#FFFFFF',
    fontSize: 8.5,
    fontWeight: '800',
    letterSpacing: 0.3,
  },
  artist: {
    color: LumeTheme.textSecondary,
    fontSize: 12,
    flex: 1,
  },
  duration: {
    color: LumeTheme.textMuted,
    fontSize: 11,
    fontVariant: ['tabular-nums'],
  },
  actions: {
    flexDirection: 'row',
    alignItems: 'center',
  },
  actionBtn: {
    width: 28,
    height: 34,
    alignItems: 'center',
    justifyContent: 'center',
  },
});
