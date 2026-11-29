import React, { useEffect, useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useLocalSearchParams, useRouter } from 'expo-router';
import { LumeCore } from '../../modules/lume-core';
import { AmbientBackdrop } from '../../src/components/AmbientBackdrop';
import { ArtworkImage } from '../../src/components/ArtworkImage';
import { BatchDownloadBanner } from '../../src/components/BatchDownloadBanner';
import { OfflineStateCard } from '../../src/components/OfflineStateCard';
import { TrackRow } from '../../src/components/TrackRow';
import { usePlayer } from '../../src/context/PlayerContext';
import { LumeTheme } from '../../src/theme';
import type { ArtistProfile } from '../../src/types';

export default function ArtistScreen() {
  const { id, source } = useLocalSearchParams<{ id: string; source?: string }>();
  const router = useRouter();
  const {
    currentTrack,
    offlineUids,
    downloadingUids,
    isOfflineMode,
    playTrack,
    downloadOffline,
    toggleLikeTrack,
  } = usePlayer();

  const [profile, setProfile] = useState<ArtistProfile | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!id) return;
    if (isOfflineMode) {
      setLoading(false);
      return;
    }
    setLoading(true);
    setError(null);
    const fetcher =
      source === 'Spotify'
        ? LumeCore.getSpotifyArtistProfile(id)
        : LumeCore.getArtistProfile(id);
    fetcher
      .then((loaded) => {
        setProfile(loaded);
        if (source === 'Spotify' && loaded.top_tracks.length > 0) {
          LumeCore.enrichSpotifyArtwork(loaded.top_tracks, 16)
            .then((map) => {
              if (Object.keys(map).length === 0) return;
              setProfile((prev) =>
                prev
                  ? {
                      ...prev,
                      top_tracks: prev.top_tracks.map((t) =>
                        map[t.uid] ? { ...t, artwork_ref: map[t.uid] } : t
                      ),
                    }
                  : prev
              );
            })
            .catch(() => {});
        }
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setLoading(false));
  }, [id, isOfflineMode, source]);

  return (
    <AmbientBackdrop>
      <SafeAreaView style={styles.root} edges={['top']}>
        <View style={styles.topBar}>
          <Pressable onPress={() => router.back()} style={styles.backBtn}>
            <Ionicons name="chevron-back" size={22} color="#FFFFFF" />
            <Text style={styles.backText}>Kembali</Text>
          </Pressable>
        </View>

        <BatchDownloadBanner />

        {isOfflineMode && !profile ? (
          <View style={{ paddingHorizontal: 16, paddingTop: 24 }}>
            <OfflineStateCard
              title="Profil artis butuh internet"
              description="Hubungkan internet untuk membuka profil artis, atau kembali untuk memutar lagu offline kamu."
              primaryLabel="Buka Lagu Offline"
              onPrimaryPress={() => router.replace('/(tabs)/offline')}
            />
          </View>
        ) : loading ? (
          <ActivityIndicator size="large" color="#FFFFFF" style={{ marginTop: 64 }} />
        ) : error || !profile ? (
          <Text style={styles.error}>{error ?? 'Profil artis tidak ditemukan.'}</Text>
        ) : (
          <ScrollView contentContainerStyle={styles.content} showsVerticalScrollIndicator={false}>
            <View style={styles.hero}>
              <ArtworkImage
                uri={profile.avatar_url}
                style={styles.avatar}
                iconName="person"
                iconSize={44}
                iconColor="rgba(255,255,255,0.65)"
              />
              <Text style={styles.name}>{profile.name}</Text>
              {profile.subscriber_label && (
                <Text style={styles.sub}>{profile.subscriber_label}</Text>
              )}

              {profile.top_tracks.length > 0 && (
                <View style={styles.heroBtnRow}>
                  <Pressable
                    onPress={() => void playTrack(profile.top_tracks[0], profile.top_tracks, false, false)}
                    style={styles.playBtn}
                  >
                    <Ionicons name="play" size={16} color={LumeTheme.inkDark} />
                    <Text style={styles.playBtnText}>Putar</Text>
                  </Pressable>
                  <Pressable
                    onPress={() => {
                      const rand =
                        profile.top_tracks[Math.floor(Math.random() * profile.top_tracks.length)];
                      void playTrack(rand, profile.top_tracks, false, true);
                    }}
                    style={styles.glassBtn}
                  >
                    <Ionicons name="shuffle" size={16} color="#FFFFFF" />
                    <Text style={styles.glassBtnText}>Acak</Text>
                  </Pressable>
                </View>
              )}
            </View>

            {profile.top_tracks.length > 0 && (
              <View style={styles.section}>
                <Text style={styles.sectionTitle}>Lagu Populer</Text>
                <View style={styles.glassListBox}>
                  {profile.top_tracks.map((track, idx) => (
                    <TrackRow
                      key={track.uid}
                      track={track}
                      rank={idx + 1}
                      isActive={currentTrack?.uid === track.uid}
                      isOffline={offlineUids.has(track.uid)}
                      isDownloading={downloadingUids.has(track.uid)}
                      onPress={() => void playTrack(track, profile.top_tracks)}
                      onDownloadPress={() => void downloadOffline(track)}
                      onLikePress={() => void toggleLikeTrack(track)}
                    />
                  ))}
                </View>
              </View>
            )}

            {[
              { title: 'Albums', items: profile.albums },
              { title: 'Singles & EP', items: profile.singles },
            ].map(
              (group) =>
                group.items.length > 0 && (
                  <View key={group.title} style={styles.section}>
                    <Text style={styles.sectionTitle}>{group.title}</Text>
                    <ScrollView
                      horizontal
                      showsHorizontalScrollIndicator={false}
                      contentContainerStyle={styles.hRow}
                    >
                      {group.items.map((album) => (
                        <Pressable
                          key={album.id}
                          onPress={() =>
                            router.push({
                              pathname: '/album/[id]',
                              params: { id: album.id, source: album.source },
                            })
                          }
                          style={styles.albumCard}
                        >
                          <ArtworkImage
                            uri={album.cover_url}
                            style={styles.albumCover}
                            iconName="disc"
                            iconSize={32}
                            iconColor="rgba(255,255,255,0.6)"
                          />
                          <Text style={styles.albumTitle} numberOfLines={1}>
                            {album.title}
                          </Text>
                          {album.year && <Text style={styles.albumYear}>{album.year}</Text>}
                        </Pressable>
                      ))}
                    </ScrollView>
                  </View>
                )
            )}
          </ScrollView>
        )}
      </SafeAreaView>
    </AmbientBackdrop>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
  topBar: { paddingHorizontal: 14, paddingVertical: 8 },
  backBtn: { flexDirection: 'row', alignItems: 'center', gap: 4 },
  backText: { color: '#FFFFFF', fontSize: 15, fontWeight: '600' },
  error: { color: '#FECDD3', textAlign: 'center', marginTop: 40, paddingHorizontal: 24 },
  content: { paddingBottom: 140 },
  hero: { alignItems: 'center', paddingVertical: 14, paddingHorizontal: 20, gap: 8 },
  avatar: {
    width: 124,
    height: 124,
    borderRadius: 62,
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.20)',
  },
  fallback: {
    backgroundColor: 'rgba(255, 255, 255, 0.10)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  name: {
    color: '#FFFFFF',
    fontSize: 26,
    fontWeight: '800',
    textAlign: 'center',
    letterSpacing: -0.4,
  },
  sub: { color: LumeTheme.textSecondary, fontSize: 13 },
  heroBtnRow: {
    flexDirection: 'row',
    gap: 10,
    marginTop: 8,
    width: '100%',
    maxWidth: 280,
  },
  playBtn: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 6,
    height: 42,
    borderRadius: 999,
    backgroundColor: '#FFFFFF',
  },
  playBtnText: { color: LumeTheme.inkDark, fontWeight: '800', fontSize: 13.5 },
  glassBtn: {
    flex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 6,
    height: 42,
    borderRadius: 999,
    backgroundColor: 'rgba(255, 255, 255, 0.11)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.18)',
  },
  glassBtnText: { color: '#FFFFFF', fontWeight: '700', fontSize: 13.5 },
  section: { marginTop: 20 },
  sectionTitle: {
    color: '#FFFFFF',
    fontSize: 18,
    fontWeight: '800',
    paddingHorizontal: 18,
    marginBottom: 10,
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
  hRow: { gap: 12, paddingHorizontal: 18 },
  albumCard: {
    width: 142,
    gap: 6,
    padding: 8,
    borderRadius: 18,
    backgroundColor: 'rgba(255, 255, 255, 0.06)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.12)',
  },
  albumCover: { width: 124, height: 124, borderRadius: 12 },
  albumTitle: { color: '#FFFFFF', fontSize: 13, fontWeight: '700' },
  albumYear: { color: LumeTheme.textSecondary, fontSize: 11.5 },
});
