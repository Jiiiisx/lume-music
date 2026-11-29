import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useRouter } from 'expo-router';
import { LumeCore } from '../../modules/lume-core';
import { AmbientBackdrop } from '../../src/components/AmbientBackdrop';
import { ArtworkImage } from '../../src/components/ArtworkImage';
import { OfflineStateCard } from '../../src/components/OfflineStateCard';
import { TrackRow } from '../../src/components/TrackRow';
import { usePlayer } from '../../src/context/PlayerContext';
import { ensureFreshSpotifyToken } from '../../src/services/spotifyAuth';
import { LumeTheme } from '../../src/theme';
import type { ArtistSummary, RemotePlaylistSummary, Track } from '../../src/types';

type SourceFilter = 'all' | 'youtube' | 'spotify' | 'local';
type CategoryFilter = 'all' | 'songs' | 'artists' | 'playlists';

const QUICK_PROMPTS = [
  'Tulus',
  'Bernadya',
  'Mahalini',
  'Hindia',
  'Nadin Amizah',
  'Lofi Chill',
  'Pop Indonesia',
  'Roadtrip Hits',
];

export default function SearchScreen() {
  const router = useRouter();
  const {
    currentTrack,
    offlineUids,
    offlineEntries,
    downloadingUids,
    isOfflineMode,
    playTrack,
    downloadOffline,
    toggleLikeTrack,
    notifyOffline,
  } = usePlayer();

  const [query, setQuery] = useState('');
  const [sourceFilter, setSourceFilter] = useState<SourceFilter>('all');
  const [categoryFilter, setCategoryFilter] = useState<CategoryFilter>('all');

  const [tracks, setTracks] = useState<Track[]>([]);
  const [artists, setArtists] = useState<ArtistSummary[]>([]);
  const [playlists, setPlaylists] = useState<RemotePlaylistSummary[]>([]);
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const searchSeqRef = useRef(0);
  const lastExecutedKeyRef = useRef('');

  const runSearch = useCallback(
    async (overrideSource?: SourceFilter, overrideQuery?: string) => {
      const trimmed = (overrideQuery ?? query).trim();
      if (!trimmed) return;
      const activeSource = overrideSource ?? sourceFilter;
      if (isOfflineMode && activeSource !== 'local') {
        notifyOffline(
          'Explore YouTube Music & Spotify membutuhkan koneksi internet. Pilih Local atau buka tab Offline.'
        );
        return;
      }
      const key = `${activeSource}::${trimmed.toLowerCase()}`;
      lastExecutedKeyRef.current = key;
      const seq = ++searchSeqRef.current;

      setSearching(true);
      setError(null);
      try {
        const nextTracks: Track[] = [];
        const nextArtists: ArtistSummary[] = [];
        const nextPlaylists: RemotePlaylistSummary[] = [];

        if (activeSource === 'all' || activeSource === 'youtube') {
          const ytm = await LumeCore.searchYtm(trimmed, 25);
          nextTracks.push(...ytm.tracks);
          nextArtists.push(...ytm.artists);
          nextPlaylists.push(...ytm.playlists);
        }

        if (activeSource === 'all' || activeSource === 'local') {
          const local = await LumeCore.searchLocalTracks(trimmed);
          nextTracks.push(...local);
        }

        if (activeSource === 'spotify' || activeSource === 'all') {
          try {
            const token = await ensureFreshSpotifyToken();
            const sp = await LumeCore.searchSpotifyCatalog(token.access_token, trimmed, 15);
            nextTracks.push(...sp.tracks);
            nextArtists.push(...sp.artists);
            nextPlaylists.push(...sp.playlists);
          } catch (spErr) {
            if (activeSource === 'spotify') {
              throw spErr;
            }
          }
        }

        if (seq !== searchSeqRef.current) return;
        setTracks(nextTracks);
        setArtists(nextArtists);
        setPlaylists(nextPlaylists);
      } catch (err) {
        if (seq !== searchSeqRef.current) return;
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        if (seq === searchSeqRef.current) {
          setSearching(false);
        }
      }
    },
    [isOfflineMode, notifyOffline, query, sourceFilter]
  );

  // Live debounced search matching Desktop (600ms after typing 3+ chars; Enter still searches immediately).
  useEffect(() => {
    const trimmed = query.trim();
    if (trimmed.length === 0) {
      lastExecutedKeyRef.current = '';
      return;
    }
    if (isOfflineMode && sourceFilter !== 'local') return;
    if (trimmed.length < 3) return;
    const key = `${sourceFilter}::${trimmed.toLowerCase()}`;
    if (key === lastExecutedKeyRef.current) return;

    const timer = setTimeout(() => {
      void runSearch(sourceFilter, trimmed);
    }, 600);
    return () => clearTimeout(timer);
  }, [isOfflineMode, query, sourceFilter, runSearch]);

  const blockedOnlineExplore = isOfflineMode && sourceFilter !== 'local';
  const hasResults = tracks.length > 0 || artists.length > 0 || playlists.length > 0;
  const showSongs = categoryFilter === 'all' || categoryFilter === 'songs';
  const showArtists = categoryFilter === 'all' || categoryFilter === 'artists';
  const showPlaylists = categoryFilter === 'all' || categoryFilter === 'playlists';

  return (
    <AmbientBackdrop>
      <SafeAreaView style={styles.container} edges={['top']}>
        <View style={styles.header}>
          <View style={styles.titleRow}>
            <Text style={styles.title}>Explore</Text>
            {isOfflineMode && (
              <View style={styles.offlinePill}>
                <Ionicons name="cloud-offline" size={12} color={LumeTheme.amber} />
                <Text style={styles.offlinePillText}>Mode Offline</Text>
              </View>
            )}
          </View>
          <View style={[styles.searchBar, blockedOnlineExplore && styles.searchBarOffline]}>
            <Ionicons
              name={blockedOnlineExplore ? 'cloud-offline-outline' : 'search'}
              size={18}
              color={blockedOnlineExplore ? LumeTheme.amber : LumeTheme.textSecondary}
            />
            <TextInput
              value={query}
              onChangeText={setQuery}
              onSubmitEditing={() => {
                if (blockedOnlineExplore) {
                  notifyOffline(
                    'Explore online tidak tersedia saat offline. Ganti ke Local atau buka tab Offline.'
                  );
                  return;
                }
                void runSearch();
              }}
              placeholder={
                blockedOnlineExplore
                  ? 'Offline — pilih Local atau buka tab Offline'
                  : sourceFilter === 'local'
                    ? 'Cari file MP3 / M4A lokal di HP...'
                    : 'Cari lagu, artis, atau playlist...'
              }
              placeholderTextColor={LumeTheme.textMuted}
              returnKeyType="search"
              autoCorrect={false}
              style={styles.input}
            />
            {query.length > 0 && (
              <Pressable
                onPress={() => {
                  searchSeqRef.current++;
                  lastExecutedKeyRef.current = '';
                  setQuery('');
                  setTracks([]);
                  setArtists([]);
                  setPlaylists([]);
                  setError(null);
                  setSearching(false);
                }}
                hitSlop={8}
              >
                <Ionicons name="close-circle" size={18} color={LumeTheme.textMuted} />
              </Pressable>
            )}
          </View>

          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            style={{ flexGrow: 0 }}
            contentContainerStyle={styles.chipRow}
          >
            {(['all', 'youtube', 'spotify', 'local'] as SourceFilter[]).map((src) => {
              const active = sourceFilter === src;
              const disabledOffline = isOfflineMode && src !== 'local';
              const label =
                src === 'all'
                  ? 'All'
                  : src === 'youtube'
                    ? 'YouTube'
                    : src === 'spotify'
                      ? 'Spotify'
                      : 'Local';
              return (
                <Pressable
                  key={src}
                  onPress={() => {
                    if (disabledOffline) {
                      setSourceFilter(src);
                      notifyOffline(
                        'Pencarian YouTube Music & Spotify membutuhkan internet. Pilih Local atau buka tab Offline.'
                      );
                      return;
                    }
                    setSourceFilter(src);
                    if (query.trim()) void runSearch(src);
                  }}
                  style={[
                    styles.chip,
                    active && !disabledOffline && styles.chipActive,
                    disabledOffline && styles.chipOffline,
                  ]}
                >
                  {disabledOffline && (
                    <Ionicons
                      name="cloud-offline-outline"
                      size={12}
                      color={LumeTheme.amber}
                      style={{ marginRight: 4 }}
                    />
                  )}
                  <Text
                    style={[
                      styles.chipText,
                      active && !disabledOffline && styles.chipTextActive,
                    ]}
                  >
                    {label}
                  </Text>
                </Pressable>
              );
            })}
          </ScrollView>

          {!blockedOnlineExplore && (
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              style={{ flexGrow: 0 }}
              contentContainerStyle={styles.chipRow}
            >
              {(['all', 'songs', 'artists', 'playlists'] as CategoryFilter[]).map((cat) => {
                const active = categoryFilter === cat;
                const label =
                  cat === 'all'
                    ? 'Semua'
                    : cat === 'songs'
                      ? tracks.length > 0
                        ? `Songs (${tracks.length})`
                        : 'Songs'
                      : cat === 'artists'
                        ? artists.length > 0
                          ? `Artists (${artists.length})`
                          : 'Artists'
                        : playlists.length > 0
                          ? `Playlists (${playlists.length})`
                          : 'Playlists';
                return (
                  <Pressable
                    key={cat}
                    onPress={() => setCategoryFilter(cat)}
                    style={[styles.subChip, active && styles.subChipActive]}
                  >
                    <Text style={[styles.subChipText, active && styles.subChipTextActive]}>
                      {label}
                    </Text>
                  </Pressable>
                );
              })}
            </ScrollView>
          )}
        </View>

        {blockedOnlineExplore ? (
          <ScrollView contentContainerStyle={styles.offlineContent} showsVerticalScrollIndicator={false}>
            <OfflineStateCard
              title="Explore tidak tersedia offline"
              description="Pencarian katalog YouTube Music & Spotify membutuhkan koneksi internet. Kamu tetap bisa mencari lagu yang sudah diunduh atau file lokal HP."
              primaryLabel={
                offlineEntries.length > 0
                  ? `Cari di ${offlineEntries.length} Lagu Offline`
                  : 'Buka Tab Offline'
              }
              onPrimaryPress={() => router.push('/(tabs)/offline')}
              secondaryLabel="Cari File Lokal"
              onSecondaryPress={() => setSourceFilter('local')}
            />
          </ScrollView>
        ) : (
          <>
            {error && <Text style={styles.error}>{error}</Text>}

            {searching ? (
              <ActivityIndicator size="large" color="#FFFFFF" style={{ marginTop: 48 }} />
            ) : (
              <ScrollView contentContainerStyle={styles.listContent} showsVerticalScrollIndicator={false}>
                {!hasResults && (
                  <View style={styles.empty}>
                    <View style={styles.emptyIconWrap}>
                      <Ionicons
                        name={sourceFilter === 'local' ? 'folder-open-outline' : 'compass-outline'}
                        size={34}
                        color="#FFFFFF"
                      />
                    </View>
                    <Text style={styles.emptyHeading}>
                      {sourceFilter === 'local' ? 'Cari Audio Lokal HP' : 'Jelajahi Musik Favorit'}
                    </Text>
                    <Text style={styles.emptyText}>
                      {sourceFilter === 'local'
                        ? 'Ketik judul lagu, artis, atau album dari file MP3/M4A yang sudah diimpor ke HP.'
                        : 'Ketik minimal 3 huruf untuk pencarian langsung dari YouTube Music, Spotify, dan file lokal HP kamu.'}
                    </Text>

                    {!isOfflineMode && sourceFilter !== 'local' && (
                      <View style={styles.promptWrap}>
                        {QUICK_PROMPTS.map((term) => (
                          <Pressable
                            key={term}
                            onPress={() => {
                              setQuery(term);
                              void runSearch(undefined, term);
                            }}
                            style={({ pressed }) => [
                              styles.promptChip,
                              pressed && styles.promptChipPressed,
                            ]}
                          >
                            <Ionicons name="sparkles-outline" size={12} color={LumeTheme.textSecondary} />
                            <Text style={styles.promptText}>{term}</Text>
                          </Pressable>
                        ))}
                      </View>
                    )}
                  </View>
                )}

            {showArtists && artists.length > 0 && (
              <View style={styles.section}>
                <Text style={styles.sectionTitle}>Artists</Text>
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  contentContainerStyle={styles.hRow}
                >
                  {artists.map((artist) => (
                    <Pressable
                      key={`${artist.source}-${artist.id}`}
                      onPress={() =>
                        router.push({
                          pathname: '/artist/[id]',
                          params: { id: artist.id, source: artist.source },
                        })
                      }
                      style={styles.artistCard}
                    >
                      <ArtworkImage
                        uri={artist.avatar_url}
                        style={styles.artistAvatar}
                        iconName="person"
                        iconSize={28}
                        iconColor="rgba(255,255,255,0.7)"
                      />
                      <Text style={styles.cardName} numberOfLines={1}>
                        {artist.name}
                      </Text>
                      <Text style={styles.cardSub} numberOfLines={1}>
                        {artist.subtitle ?? (artist.source === 'Spotify' ? 'Spotify' : 'YouTube Music')}
                      </Text>
                    </Pressable>
                  ))}
                </ScrollView>
              </View>
            )}

            {showSongs && tracks.length > 0 && (
              <View style={styles.section}>
                <Text style={styles.sectionTitle}>Songs</Text>
                <View style={styles.glassListBox}>
                  {tracks.map((item) => (
                    <TrackRow
                      key={item.uid}
                      track={item}
                      isActive={currentTrack?.uid === item.uid}
                      isOffline={offlineUids.has(item.uid)}
                      isDownloading={downloadingUids.has(item.uid)}
                      onPress={() => void playTrack(item, tracks)}
                      onDownloadPress={() => void downloadOffline(item)}
                      onLikePress={() => void toggleLikeTrack(item)}
                    />
                  ))}
                </View>
              </View>
            )}

            {showPlaylists && playlists.length > 0 && (
              <View style={styles.section}>
                <Text style={styles.sectionTitle}>Playlists</Text>
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  contentContainerStyle={styles.hRow}
                >
                  {playlists.map((pl) => (
                    <Pressable
                      key={`${pl.source}-${pl.id}`}
                      onPress={() =>
                        router.push({
                          pathname: '/remote-playlist/[id]',
                          params: { id: pl.id, source: pl.source },
                        })
                      }
                      style={styles.plCard}
                    >
                      <ArtworkImage
                        uri={pl.cover_url}
                        style={styles.plCover}
                        iconName="musical-notes"
                        iconSize={32}
                        iconColor="rgba(255,255,255,0.7)"
                      />
                      <Text style={styles.cardName} numberOfLines={1}>
                        {pl.name}
                      </Text>
                      <Text style={styles.cardSub} numberOfLines={1}>
                        {pl.owner ?? (pl.source === 'Spotify' ? 'Spotify' : 'YouTube Music')}
                      </Text>
                    </Pressable>
                  ))}
                </ScrollView>
              </View>
            )}
          </ScrollView>
            )}
          </>
        )}
      </SafeAreaView>
    </AmbientBackdrop>
  );
}

const styles = StyleSheet.create({
  container: {
    flex: 1,
  },
  header: {
    paddingHorizontal: 18,
    paddingTop: 10,
    paddingBottom: 10,
    gap: 10,
  },
  title: {
    color: '#FFFFFF',
    fontSize: 28,
    fontWeight: '800',
    letterSpacing: -0.6,
  },
  searchBar: {
    flexDirection: 'row',
    alignItems: 'center',
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
    borderRadius: 16,
    paddingHorizontal: 14,
    height: 46,
    gap: 10,
  },
  input: {
    flex: 1,
    color: '#FFFFFF',
    fontSize: 15,
  },
  chipRow: {
    gap: 8,
    paddingRight: 18,
  },
  chip: {
    paddingHorizontal: 15,
    paddingVertical: 6.5,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.08)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.14)',
  },
  chipActive: {
    backgroundColor: '#FFFFFF',
    borderColor: '#FFFFFF',
  },
  chipText: {
    color: LumeTheme.textSecondary,
    fontSize: 12.5,
    fontWeight: '700',
  },
  chipTextActive: {
    color: LumeTheme.inkDark,
    fontWeight: '800',
  },
  subChip: {
    paddingHorizontal: 12,
    paddingVertical: 5.5,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.06)',
    borderWidth: 1,
    borderColor: 'transparent',
  },
  subChipActive: {
    backgroundColor: 'rgba(255, 255, 255, 0.20)',
    borderColor: 'rgba(255, 255, 255, 0.28)',
  },
  subChipText: {
    color: LumeTheme.textSecondary,
    fontSize: 12,
    fontWeight: '600',
  },
  subChipTextActive: {
    color: '#FFFFFF',
    fontWeight: '700',
  },
  error: {
    color: '#FECDD3',
    paddingHorizontal: 18,
    marginBottom: 8,
    fontSize: 13,
  },
  listContent: {
    paddingBottom: 170,
  },
  section: {
    marginBottom: 22,
  },
  sectionTitle: {
    color: '#FFFFFF',
    fontSize: 18,
    fontWeight: '800',
    paddingHorizontal: 18,
    marginBottom: 10,
    letterSpacing: -0.2,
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
  hRow: {
    gap: 12,
    paddingHorizontal: 18,
  },
  artistCard: {
    width: 112,
    alignItems: 'center',
    gap: 6,
    padding: 8,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.06)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.11)',
  },
  artistAvatar: {
    width: 88,
    height: 88,
    borderRadius: 44,
  },
  plCard: {
    width: 142,
    gap: 6,
    padding: 8,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.06)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.11)',
  },
  plCover: {
    width: 124,
    height: 124,
    borderRadius: 12,
  },
  artFallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  cardName: {
    color: '#FFFFFF',
    fontSize: 13.5,
    fontWeight: '700',
    textAlign: 'center',
  },
  cardSub: {
    color: LumeTheme.textSecondary,
    fontSize: 11.5,
    textAlign: 'center',
  },
  empty: {
    alignItems: 'center',
    paddingHorizontal: 28,
    paddingTop: 34,
    gap: 10,
  },
  emptyIconWrap: {
    width: 64,
    height: 64,
    borderRadius: 20,
    backgroundColor: 'rgba(255, 255, 255, 0.09)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.16)',
    alignItems: 'center',
    justifyContent: 'center',
    marginBottom: 4,
  },
  emptyHeading: {
    color: '#FFFFFF',
    fontSize: 18,
    fontWeight: '800',
  },
  emptyText: {
    color: LumeTheme.textSecondary,
    fontSize: 13.5,
    textAlign: 'center',
    lineHeight: 20,
  },
  promptWrap: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    justifyContent: 'center',
    gap: 8,
    marginTop: 14,
  },
  promptChip: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    paddingHorizontal: 13,
    paddingVertical: 8,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.08)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.15)',
  },
  promptChipPressed: {
    backgroundColor: 'rgba(255, 255, 255, 0.18)',
  },
  promptText: {
    color: '#FFFFFF',
    fontSize: 12.5,
    fontWeight: '600',
  },
  titleRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: 10,
  },
  offlinePill: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    paddingHorizontal: 10,
    paddingVertical: 5,
    borderRadius: 999,
    backgroundColor: 'rgba(251, 191, 36, 0.14)',
    borderWidth: 1,
    borderColor: 'rgba(251, 191, 36, 0.30)',
  },
  offlinePillText: {
    color: '#FDE68A',
    fontSize: 11.5,
    fontWeight: '800',
  },
  searchBarOffline: {
    opacity: 0.65,
    borderColor: 'rgba(251, 191, 36, 0.25)',
  },
  chipOffline: {
    flexDirection: 'row',
    alignItems: 'center',
    opacity: 0.55,
  },
  offlineContent: {
    paddingHorizontal: 16,
    paddingTop: 12,
    paddingBottom: 170,
  },
});
