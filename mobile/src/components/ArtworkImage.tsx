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
  const trimmed = uri?.trim() ?? '';
  const canRenderImage = trimmed.length > 0 && failedUri !== trimmed;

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
        source={{ uri: trimmed }}
        style={styles.fill}
        onError={() => setFailedUri(trimmed)}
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
