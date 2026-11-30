import React, { useState } from 'react';
import {
  Image,
  type ImageStyle,
  type StyleProp,
  StyleSheet,
  View,
  type ViewStyle,
} from 'react-native';
import { Ionicons } from '@expo/vector-icons';

interface ArtworkImageProps {
  uri: string | null | undefined;
  style: StyleProp<ImageStyle>;
  fallbackStyle?: StyleProp<ViewStyle>;
  iconName?: React.ComponentProps<typeof Ionicons>['name'];
  iconSize?: number;
  iconColor?: string;
}

/**
 * Downscales remote Google (`googleusercontent.com`) and Spotify (`i.scdn.co`) cover URLs when
 * rendered as small list/card thumbnails, saving ~60-80% image bandwidth while keeping full HD
 * for large Now Playing / Driving / Hero artwork. Local `file://` URIs are left untouched.
 */
export function optimizeArtworkUrl(uri: string, targetPx?: number): string {
  const trimmed = uri.trim();
  if (!trimmed || trimmed.startsWith('file://') || !targetPx || targetPx > 160) {
    return trimmed;
  }

  if (trimmed.includes('googleusercontent.com')) {
    const eqIdx = trimmed.lastIndexOf('=');
    if (eqIdx !== -1) {
      const prefix = trimmed.slice(0, eqIdx);
      const suffix = trimmed.slice(eqIdx + 1);
      if (suffix.startsWith('w') && suffix.includes('-h')) {
        const px = targetPx <= 72 ? 180 : 256;
        const parts = suffix.split('-').map((part) => {
          if (/^w\d+$/.test(part)) return `w${px}`;
          if (/^h\d+$/.test(part)) return `h${px}`;
          return part;
        });
        return `${prefix}=${parts.join('-')}`;
      }
    }
    return trimmed;
  }

  if (trimmed.includes('i.scdn.co/image/ab67616d0000b273')) {
    return trimmed.replace('ab67616d0000b273', 'ab67616d00001e02');
  }

  return trimmed;
}

/**
 * Resilient album/artist/playlist artwork renderer.
 *
 * Automatically falls back to a frosted music-note tile whenever `uri` is missing OR
 * fails to load (for example, HTTPS artwork in Airplane Mode before local cover backfill
 * finishes), preventing empty transparent holes in lists, carousels, and MiniPlayer.
 */
export const ArtworkImage = React.memo(function ArtworkImage({
  uri,
  style,
  fallbackStyle,
  iconName = 'musical-note',
  iconSize = 18,
  iconColor = 'rgba(255,255,255,0.72)',
}: ArtworkImageProps) {
  const [failedUri, setFailedUri] = useState<string | null>(null);
  const flat = StyleSheet.flatten(style);
  const dimW = typeof flat?.width === 'number' ? flat.width : undefined;
  const dimH = typeof flat?.height === 'number' ? flat.height : undefined;
  const maxDim =
    dimW !== undefined && dimH !== undefined
      ? Math.max(dimW, dimH)
      : (dimW ?? dimH);
  const resolvedUri = optimizeArtworkUrl(uri ?? '', maxDim);
  const canRenderImage = resolvedUri.length > 0 && failedUri !== resolvedUri;

  if (!canRenderImage) {
    return (
      <View style={[style as StyleProp<ViewStyle>, styles.fallback, fallbackStyle]}>
        <Ionicons name={iconName} size={iconSize} color={iconColor} />
      </View>
    );
  }

  return (
    <View style={[style as StyleProp<ViewStyle>, styles.shell]}>
      <Image
        source={{ uri: resolvedUri }}
        style={styles.fill}
        onError={() => setFailedUri(resolvedUri)}
      />
    </View>
  );
});

const styles = StyleSheet.create({
  shell: {
    overflow: 'hidden',
    backgroundColor: 'rgba(255, 255, 255, 0.08)',
  },
  fill: {
    width: '100%',
    height: '100%',
  },
  fallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
});
