use std::cell::RefCell;
use std::sync::Arc;

use lume_core::{Track, TrackSource};

use crate::views::browse::{matches_source_filter, sort_playlist_tracks};
use crate::views::{PlaylistSort, SourceFilter};

const RAW_CACHE_CAPACITY: usize = 6;
const SORTED_CACHE_CAPACITY: usize = 4;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv_write_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
    // Delimit variable-length fields so adjacent strings cannot collide.
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(FNV_PRIME);
}

#[inline]
fn fnv_write_u64(hash: &mut u64, val: u64) {
    for b in val.to_le_bytes() {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

/// Computes a fast, allocation-free 64-bit fingerprint over all user-visible and
/// playback-relevant track fields so cached `Arc<[Track]>` snapshots auto-invalidate
/// on any reorder, metadata edit, like toggle, or playlist change.
pub fn fingerprint_tracks(tracks: &[Track]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    fnv_write_u64(&mut h, tracks.len() as u64);
    for t in tracks {
        fnv_write_bytes(&mut h, t.uid.as_bytes());
        fnv_write_u64(&mut h, u64::from(t.is_liked));
        fnv_write_u64(&mut h, t.duration_ms);
        fnv_write_bytes(&mut h, t.title.as_bytes());
        fnv_write_u64(&mut h, t.artists.len() as u64);
        for a in &t.artists {
            fnv_write_bytes(&mut h, a.as_bytes());
        }
        if let Some(alb) = &t.album {
            fnv_write_u64(&mut h, 1);
            fnv_write_bytes(&mut h, alb.as_bytes());
        } else {
            fnv_write_u64(&mut h, 0);
        }
        if let Some(art) = &t.artwork_ref {
            fnv_write_u64(&mut h, 1);
            fnv_write_bytes(&mut h, art.as_bytes());
        } else {
            fnv_write_u64(&mut h, 0);
        }
        match &t.source {
            TrackSource::Spotify { id } => {
                fnv_write_u64(&mut h, 1);
                fnv_write_bytes(&mut h, id.as_bytes());
            }
            TrackSource::YouTubeMusic { video_id } => {
                fnv_write_u64(&mut h, 2);
                fnv_write_bytes(&mut h, video_id.as_bytes());
            }
            TrackSource::Local { path } => {
                fnv_write_u64(&mut h, 3);
                fnv_write_bytes(&mut h, path.to_string_lossy().as_bytes());
            }
        }
    }
    h
}

#[derive(Clone)]
struct TrackListKey {
    len: usize,
    hash: u64,
    first_uid: String,
    last_uid: String,
}

impl TrackListKey {
    fn from_slice_with_hash(tracks: &[Track], hash: u64) -> Self {
        Self {
            len: tracks.len(),
            hash,
            first_uid: tracks.first().map(|t| t.uid.clone()).unwrap_or_default(),
            last_uid: tracks.last().map(|t| t.uid.clone()).unwrap_or_default(),
        }
    }

    fn matches(&self, tracks: &[Track], hash: u64) -> bool {
        self.len == tracks.len()
            && self.hash == hash
            && tracks
                .first()
                .map(|t| t.uid.as_str())
                .unwrap_or("")
                == self.first_uid
            && tracks
                .last()
                .map(|t| t.uid.as_str())
                .unwrap_or("")
                == self.last_uid
    }
}

struct RawTrackCacheEntry {
    key: TrackListKey,
    tracks: Arc<[Track]>,
}

/// Cached sorted & filtered playlist projection used by `view_browse` so
/// 100ms audio progress ticks and scroll events do not re-sort or re-clone
/// hundreds of `Track` structs on every frame.
#[derive(Clone)]
pub struct CachedSortedPlaylist {
    pub tracks: Arc<[Track]>,
    pub orig_positions: Arc<[usize]>,
}

struct SortedPlaylistCacheEntry {
    key: TrackListKey,
    sort: PlaylistSort,
    filter: SourceFilter,
    result: CachedSortedPlaylist,
}

thread_local! {
    static EMPTY_TRACKS: Arc<[Track]> = Arc::from([]);
    static EMPTY_POSITIONS: Arc<[usize]> = Arc::from([]);
    static RAW_CACHE: RefCell<Vec<RawTrackCacheEntry>> = const { RefCell::new(Vec::new()) };
    static SORTED_CACHE: RefCell<Vec<SortedPlaylistCacheEntry>> = const { RefCell::new(Vec::new()) };
}

fn empty_tracks_arc() -> Arc<[Track]> {
    EMPTY_TRACKS.with(Arc::clone)
}

fn empty_positions_arc() -> Arc<[usize]> {
    EMPTY_POSITIONS.with(Arc::clone)
}

/// Returns a shared `Arc<[Track]>` snapshot for `tracks`, reusing the cached `Arc`
/// across redraws whenever the slice contents have not changed.
pub fn cached_track_arc(tracks: &[Track]) -> Arc<[Track]> {
    if tracks.is_empty() {
        return empty_tracks_arc();
    }
    let hash = fingerprint_tracks(tracks);
    RAW_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|e| e.key.matches(tracks, hash)) {
            let entry = cache.remove(pos);
            let arc = Arc::clone(&entry.tracks);
            cache.push(entry);
            return arc;
        }
        let arc: Arc<[Track]> = Arc::from(tracks);
        if cache.len() >= RAW_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push(RawTrackCacheEntry {
            key: TrackListKey::from_slice_with_hash(tracks, hash),
            tracks: Arc::clone(&arc),
        });
        arc
    })
}

/// Returns cached sorted & source-filtered playlist tracks plus their original DB indices.
pub fn cached_sorted_playlist(
    tracks: &[Track],
    sort: PlaylistSort,
    filter: SourceFilter,
) -> CachedSortedPlaylist {
    if tracks.is_empty() {
        return CachedSortedPlaylist {
            tracks: empty_tracks_arc(),
            orig_positions: empty_positions_arc(),
        };
    }
    let hash = fingerprint_tracks(tracks);
    SORTED_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache
            .iter()
            .position(|e| e.sort == sort && e.filter == filter && e.key.matches(tracks, hash))
        {
            let entry = cache.remove(pos);
            let out = entry.result.clone();
            cache.push(entry);
            return out;
        }

        let entries: Vec<(usize, &Track)> = sort_playlist_tracks(tracks, sort)
            .into_iter()
            .filter(|(_, t)| matches_source_filter(&t.source, filter))
            .collect();
        let mut sorted_tracks = Vec::with_capacity(entries.len());
        let mut orig_positions = Vec::with_capacity(entries.len());
        for (orig_pos, track) in entries {
            orig_positions.push(orig_pos);
            sorted_tracks.push(track.clone());
        }
        let result = CachedSortedPlaylist {
            tracks: Arc::from(sorted_tracks),
            orig_positions: Arc::from(orig_positions),
        };
        if cache.len() >= SORTED_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push(SortedPlaylistCacheEntry {
            key: TrackListKey::from_slice_with_hash(tracks, hash),
            sort,
            filter,
            result: result.clone(),
        });
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::PlaylistSortField;

    fn mk_track(id: &str, title: &str, liked: bool) -> Track {
        let source = TrackSource::YouTubeMusic {
            video_id: id.to_string(),
        };
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.to_string(),
            artists: vec!["Artist".to_string()],
            album: Some("Album".to_string()),
            duration_ms: 180_000,
            artwork_ref: None,
            is_liked: liked,
        }
    }

    #[test]
    fn cached_track_arc_reuses_allocation_until_mutated() {
        let mut tracks = vec![mk_track("a", "Alpha", false), mk_track("b", "Beta", false)];
        let first = cached_track_arc(&tracks);
        let second = cached_track_arc(&tracks);
        assert!(Arc::ptr_eq(&first, &second));

        tracks[0].is_liked = true;
        let third = cached_track_arc(&tracks);
        assert!(!Arc::ptr_eq(&first, &third));
        assert!(third[0].is_liked);
    }

    #[test]
    fn cached_sorted_playlist_reuses_and_invalidates_on_sort_or_filter_change() {
        let tracks = vec![
            mk_track("z", "Zebra", false),
            mk_track("a", "Apple", false),
        ];
        let mut sort = PlaylistSort::default();
        sort.select(PlaylistSortField::Title);

        let first = cached_sorted_playlist(&tracks, sort, SourceFilter::All);
        let second = cached_sorted_playlist(&tracks, sort, SourceFilter::All);
        assert!(Arc::ptr_eq(&first.tracks, &second.tracks));
        assert!(Arc::ptr_eq(&first.orig_positions, &second.orig_positions));
        assert_eq!(&*first.orig_positions, &[1, 0]);

        let filtered = cached_sorted_playlist(&tracks, sort, SourceFilter::Spotify);
        assert!(filtered.tracks.is_empty());
        assert!(filtered.orig_positions.is_empty());
    }
}
