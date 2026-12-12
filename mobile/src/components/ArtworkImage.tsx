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
import { useCellularDataSaver } from '../context/PlayerContext';
import { optimizeArtworkUrl as optimizeArtworkUrlCore } from '../utils/artworkUrl';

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
 * rendered as small list/card thumbnails or under Cellular Data Saver. Local `file://` URIs are untouched.
 */
export function optimizeArtworkUrl(uri: string, targetPx?: number, dataSaver = false): string {
  return optimizeArtworkUrlCore(uri, { targetPx, dataSaver });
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
  const cellularSaver = useCellularDataSaver();
  const flat = StyleSheet.flatten(style);
  const dimW = typeof flat?.width === 'number' ? flat.width : undefined;
  const dimH = typeof flat?.height === 'number' ? flat.height : undefined;
  const maxDim =
    dimW !== undefined && dimH !== undefined
      ? Math.max(dimW, dimH)
      : (dimW ?? dimH);
  const resolvedUri = optimizeArtworkUrl(uri ?? '', maxDim, cellularSaver);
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
        source={{ uri: resolvedUri, cache: 'force-cache' }}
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
