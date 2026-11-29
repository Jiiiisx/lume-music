use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use lume_core::{
    primary_artist_key, track_identity_key, CoreError, MusicProvider, Track, TrackSource,
};
use lume_storage::Database;

use crate::spotify::{
    build_fallback_search_query, resolve_spotify_to_ytm_video_id, select_best_ytm_match,
};
use crate::ytm::YouTubeMusicProvider;

const MAX_SEEDS: usize = 3;
const PER_SEED_RADIO_LIMIT: usize = 20;
const MAX_TRACKS_PER_ARTIST: usize = 2;

/// Blends candidate lists from multiple radio seeds via round-robin, removes any track already
/// present in `exclude_tracks` (matching both canonical UID and source-agnostic normalized
/// `title::artist`), enforces a per-artist cap, and avoids consecutive tracks by the same artist.
pub fn blend_and_filter_recommendations(
    per_seed_lists: Vec<Vec<Track>>,
    exclude_tracks: &[Track],
    limit: usize,
) -> Vec<Track> {
    if limit == 0 || per_seed_lists.is_empty() {
        return Vec::new();
    }

    let mut seen_uids: HashSet<String> = exclude_tracks.iter().map(|t| t.uid.clone()).collect();
    let mut seen_keys: HashSet<String> = exclude_tracks.iter().map(track_identity_key).collect();

    // Round-robin across seeds so all seed tracks contribute fairly to the playlist vibe.
    let max_len = per_seed_lists.iter().map(Vec::len).max().unwrap_or(0);
    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    let mut filtered: Vec<Track> = Vec::with_capacity(limit * 2);

    for idx in 0..max_len {
        for list in &per_seed_lists {
            let Some(track) = list.get(idx) else {
                continue;
            };
            if track.title.trim().is_empty() {
                continue;
            }
            let key = track_identity_key(track);
            if seen_uids.contains(&track.uid) || seen_keys.contains(&key) {
                continue;
            }
            let artist_key = primary_artist_key(track);
            let count = artist_counts.entry(artist_key).or_insert(0);
            if *count >= MAX_TRACKS_PER_ARTIST {
                continue;
            }
            *count += 1;
            seen_uids.insert(track.uid.clone());
            seen_keys.insert(key);
            filtered.push(track.clone());
            if filtered.len() >= limit * 2 {
                break;
            }
        }
        if filtered.len() >= limit * 2 {
            break;
        }
    }

    // Space out candidates so identical artists do not appear back-to-back when avoidable.
    let mut spaced = Vec::with_capacity(limit.min(filtered.len()));
    let mut remaining = filtered;
    let mut last_artist: Option<String> = None;

    while spaced.len() < limit && !remaining.is_empty() {
        let pick_idx = match last_artist.as_deref() {
            Some(prev) => remaining
                .iter()
                .position(|t| primary_artist_key(t) != prev)
                .unwrap_or(0),
            None => 0,
        };
        let chosen = remaining.remove(pick_idx);
        last_artist = Some(primary_artist_key(&chosen));
        spaced.push(chosen);
    }

    spaced
}

async fn resolve_seed_video_id(
    seed: &Track,
    ytm: &YouTubeMusicProvider,
    db: Option<&Mutex<Database>>,
) -> Result<Option<String>, CoreError> {
    match &seed.source {
        TrackSource::YouTubeMusic { video_id } => {
            let trimmed = video_id.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        TrackSource::Spotify { .. } => {
            if let Some(db_mtx) = db {
                match resolve_spotify_to_ytm_video_id(seed, db_mtx, ytm, false).await {
                    Ok(matched) => Ok(Some(matched.yt_video_id)),
                    Err(e @ CoreError::Network(_)) => Err(e),
                    Err(_) => Ok(None),
                }
            } else {
                let query = build_fallback_search_query(seed);
                let candidates = ytm.search(&query, 4).await?;
                Ok(select_best_ytm_match(seed, &candidates, None).map(|m| m.yt_video_id))
            }
        }
        TrackSource::Local { .. } => {
            let query = build_fallback_search_query(seed);
            if query.trim().is_empty() {
                return Ok(None);
            }
            let candidates = ytm.search(&query, 4).await?;
            Ok(select_best_ytm_match(seed, &candidates, None).map(|m| m.yt_video_id))
        }
    }
}

/// Generates Smart Shuffle recommendations using YouTube Music's anonymous AutoMix / Radio
/// (`RDAMVM<video_id>`) seeded from up to 3 tracks across any source (YouTube Music, Spotify,
/// or Local files). Returns `Err(CoreError::Network(_))` when offline / unreachable so callers
/// can cleanly fall back to normal shuffle.
pub async fn generate_smart_shuffle_recommendations(
    ytm: &YouTubeMusicProvider,
    db: Option<&Mutex<Database>>,
    seed_tracks: &[Track],
    exclude_tracks: &[Track],
    limit: usize,
) -> Result<Vec<Track>, CoreError> {
    if limit == 0 || seed_tracks.is_empty() {
        return Ok(Vec::new());
    }

    let mut seed_video_ids: Vec<String> = Vec::with_capacity(MAX_SEEDS);
    let mut seen_video_ids: HashSet<String> = HashSet::with_capacity(MAX_SEEDS);
    let mut first_error: Option<CoreError> = None;

    for seed in seed_tracks.iter().take(MAX_SEEDS + 2) {
        if seed_video_ids.len() >= MAX_SEEDS {
            break;
        }
        match resolve_seed_video_id(seed, ytm, db).await {
            Ok(Some(vid)) => {
                if seen_video_ids.insert(vid.clone()) {
                    seed_video_ids.push(vid);
                }
            }
            Ok(None) => {}
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
    }

    if seed_video_ids.is_empty() {
        if let Some(err) = first_error {
            return Err(err);
        }
        return Ok(Vec::new());
    }

    let mut per_seed_lists: Vec<Vec<Track>> = Vec::with_capacity(seed_video_ids.len());
    let mut radio_err: Option<CoreError> = None;

    for vid in &seed_video_ids {
        match ytm.fetch_track_radio(vid, PER_SEED_RADIO_LIMIT).await {
            Ok(tracks) if !tracks.is_empty() => per_seed_lists.push(tracks),
            Ok(_) => {}
            Err(err) => {
                if radio_err.is_none() {
                    radio_err = Some(err);
                }
            }
        }
    }

    if per_seed_lists.is_empty() {
        if let Some(err) = radio_err.or(first_error) {
            return Err(err);
        }
        return Ok(Vec::new());
    }

    let mut combined_excludes: Vec<Track> =
        Vec::with_capacity(exclude_tracks.len() + seed_tracks.len());
    combined_excludes.extend_from_slice(exclude_tracks);
    combined_excludes.extend_from_slice(seed_tracks);

    Ok(blend_and_filter_recommendations(
        per_seed_lists,
        &combined_excludes,
        limit,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ytm_track(id: &str, title: &str, artist: &str) -> Track {
        let source = TrackSource::YouTubeMusic {
            video_id: id.to_string(),
        };
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.to_string(),
            artists: vec![artist.to_string()],
            album: None,
            duration_ms: 210_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    #[test]
    fn blends_seeds_round_robin_dedups_cross_source_and_caps_artists() {
        let excluded = vec![Track {
            uid: "spotify:sp001".into(),
            source: TrackSource::Spotify {
                id: "sp001".into(),
            },
            title: "Die With A Smile".into(),
            artists: vec!["Lady Gaga".into(), "Bruno Mars".into()],
            album: None,
            duration_ms: 251_000,
            artwork_ref: None,
            is_liked: false,
        }];

        let seed_a = vec![
            // Duplicate of excluded Spotify track with YTM suffix
            ytm_track("v_dup", "Die With A Smile (Official Video)", "Lady Gaga"),
            ytm_track("a1", "Alpha One", "Artist Alpha"),
            ytm_track("a2", "Alpha Two", "Artist Alpha"),
            ytm_track("a3", "Alpha Three", "Artist Alpha"), // Exceeds per-artist cap (2)
        ];
        let seed_b = vec![
            ytm_track("b1", "Beta One", "Artist Beta"),
            ytm_track("b2", "Gamma One", "Artist Gamma"),
        ];

        let out = blend_and_filter_recommendations(vec![seed_a, seed_b], &excluded, 10);
        let ids: Vec<&str> = out.iter().map(|t| t.uid.as_str()).collect();

        // Duplicate removed, 3rd track by Artist Alpha capped out
        assert!(!ids.contains(&"ytm:v_dup"));
        assert!(!ids.contains(&"ytm:a3"));
        assert_eq!(out.len(), 4);

        // No two consecutive tracks share the same primary artist
        for pair in out.windows(2) {
            assert_ne!(primary_artist_key(&pair[0]), primary_artist_key(&pair[1]));
        }
    }
}
