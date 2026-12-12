export interface OptimizeArtworkOptions {
  /** Layout pixel dimension of the rendered image (if known). */
  targetPx?: number;
  /** True when the image is heavily blurred as an ambient backdrop (64-96px is visually identical and saves >95%). */
  blurBackdrop?: boolean;
  /** True when cellular data saver is active (caps even hero covers to 256-300px). */
  dataSaver?: boolean;
}

function resizeGoogleArtwork(url: string, px: number): string {
  const eqIdx = url.lastIndexOf('=');
  if (eqIdx === -1) return url;
  const prefix = url.slice(0, eqIdx);
  const suffix = url.slice(eqIdx + 1);
  if (!suffix.startsWith('w') || !suffix.includes('-h')) {
    return url;
  }
  const parts = suffix.split('-').map((part) => {
    if (/^w\d+$/.test(part)) return `w${px}`;
    if (/^h\d+$/.test(part)) return `h${px}`;
    return part;
  });
  return `${prefix}=${parts.join('-')}`;
}

/**
 * Rewrites remote Google (`googleusercontent.com`) and Spotify (`i.scdn.co`) cover URLs
 * to match actual display size, heavy blur backdrops, and cellular Data Saver mode.
 * Local `file://` URIs are always returned untouched.
 */
export function optimizeArtworkUrl(
  uri: string | null | undefined,
  opts: OptimizeArtworkOptions = {}
): string {
  const trimmed = (uri ?? '').trim();
  if (!trimmed || trimmed.startsWith('file://')) {
    return trimmed;
  }

  const { targetPx, blurBackdrop = false, dataSaver = false } = opts;

  if (blurBackdrop) {
    if (trimmed.includes('googleusercontent.com')) {
      return resizeGoogleArtwork(trimmed, 96);
    }
    if (trimmed.includes('i.scdn.co/image/ab67616d0000b273')) {
      return trimmed.replace('ab67616d0000b273', 'ab67616d00004851');
    }
    if (trimmed.includes('i.scdn.co/image/ab67616d00001e02')) {
      return trimmed.replace('ab67616d00001e02', 'ab67616d00004851');
    }
    return trimmed;
  }

  if (trimmed.includes('googleusercontent.com')) {
    if (dataSaver) {
      const px = !targetPx ? 256 : targetPx <= 64 ? 120 : targetPx <= 160 ? 180 : 256;
      return resizeGoogleArtwork(trimmed, px);
    }
    if (targetPx && targetPx <= 160) {
      const px = targetPx <= 72 ? 180 : 256;
      return resizeGoogleArtwork(trimmed, px);
    }
    return trimmed;
  }

  if (trimmed.includes('i.scdn.co/image/ab67616d0000b273')) {
    if (dataSaver) {
      // 64x64 for tiny list icons, 300x300 for everything else on cellular saver.
      if (targetPx && targetPx <= 56) {
        return trimmed.replace('ab67616d0000b273', 'ab67616d00004851');
      }
      return trimmed.replace('ab67616d0000b273', 'ab67616d00001e02');
    }
    if (targetPx && targetPx <= 160) {
      return trimmed.replace('ab67616d0000b273', 'ab67616d00001e02');
    }
  }

  return trimmed;
}
