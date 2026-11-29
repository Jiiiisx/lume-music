use std::collections::HashSet;

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

use crate::models::{RepeatMode, ShuffleMode, Track};

/// Extracts a normalized primary artist key for artist-spacing and deduplication.
pub fn primary_artist_key(track: &Track) -> String {
    let raw = track
        .artists
        .first()
        .map(String::as_str)
        .unwrap_or("unknown");
    normalize_identity_token(raw)
}

/// Returns a source-agnostic normalized identity key (`"title::artist"`) so a Spotify track
/// and its equivalent YouTube Music track (even with `(Official Video)` / `(feat. ...)`)
/// are recognized as the same song during Smart Shuffle deduplication.
pub fn track_identity_key(track: &Track) -> String {
    let clean_title = strip_bracketed_suffixes(&track.title);
    let title_norm = normalize_identity_token(&clean_title);
    let artist_norm = primary_artist_key(track);
    format!("{title_norm}::{artist_norm}")
}

fn strip_bracketed_suffixes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut paren_depth: u32 = 0;
    let mut bracket_depth: u32 = 0;
    for ch in input.chars() {
        match ch {
            '(' => paren_depth = paren_depth.saturating_add(1),
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '[' => bracket_depth = bracket_depth.saturating_add(1),
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            _ if paren_depth == 0 && bracket_depth == 0 => out.push(ch),
            _ => {}
        }
    }
    // Also strip trailing " - Remastered..." or " - Radio Edit" suffixes.
    if let Some(idx) = out.find(" - ") {
        let tail = out[idx + 3..].to_ascii_lowercase();
        if tail.contains("remaster")
            || tail.contains("official")
            || tail.contains("audio")
            || tail.contains("video")
            || tail.contains("lyric")
            || tail.contains("radio edit")
            || tail.contains("live")
        {
            out.truncate(idx);
        }
    }
    out
}

fn normalize_identity_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// Outcome of a queue navigation or mutation step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueActionResult {
    Play(Track),
    RestartCurrent,
    Stopped,
}

/// Serializable snapshot of the queue for session persistence across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct QueueSnapshot {
    pub natural_order: Vec<Track>,
    pub order: Vec<usize>,
    pub current_pos: Option<usize>,
    pub history: Vec<usize>,
    pub shuffle: bool,
    #[serde(default)]
    pub shuffle_mode: Option<ShuffleMode>,
    #[serde(default)]
    pub smart_uids: Vec<String>,
    pub repeat: RepeatMode,
}

/// Unified multi-source playback queue with shuffle, Smart Shuffle, repeat, and play history.
#[derive(Debug, Clone, Default)]
pub struct QueueEngine {
    natural_order: Vec<Track>,
    order: Vec<usize>,
    current_pos: Option<usize>,
    history: Vec<usize>,
    shuffle_mode: ShuffleMode,
    smart_uids: HashSet<String>,
    repeat: RepeatMode,
}

impl QueueEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_tracks(&mut self, tracks: Vec<Track>, start_index: usize) -> Option<&Track> {
        self.natural_order = tracks;
        self.history.clear();
        self.smart_uids.clear();

        if self.natural_order.is_empty() {
            self.order.clear();
            self.current_pos = None;
            return None;
        }

        let clamped_start = start_index.min(self.natural_order.len() - 1);
        if self.shuffle_mode.is_shuffled() {
            let mut remaining: Vec<usize> = (0..self.natural_order.len())
                .filter(|&i| i != clamped_start)
                .collect();
            let mut rng = rand::rng();
            remaining.shuffle(&mut rng);
            self.order = std::iter::once(clamped_start).chain(remaining).collect();
            self.current_pos = Some(0);
        } else {
            self.order = (0..self.natural_order.len()).collect();
            self.current_pos = Some(clamped_start);
        }

        self.current()
    }

    pub fn add_to_queue(&mut self, track: Track) {
        let idx = self.natural_order.len();
        self.natural_order.push(track);
        self.order.push(idx);
        if self.current_pos.is_none() {
            self.current_pos = Some(0);
        }
    }

    pub fn play_next(&mut self, track: Track) {
        let idx = self.natural_order.len();
        self.natural_order.push(track);
        match self.current_pos {
            Some(pos) if pos < self.order.len() => {
                self.order.insert(pos + 1, idx);
            }
            _ => {
                self.order.insert(0, idx);
                self.current_pos = Some(0);
            }
        }
    }

    pub fn jump_to(&mut self, index: usize) -> QueueActionResult {
        if index >= self.order.len() {
            return self
                .current()
                .cloned()
                .map(QueueActionResult::Play)
                .unwrap_or(QueueActionResult::Stopped);
        }
        if let Some(cur) = self.current_pos {
            if cur != index {
                if let Some(&nat_idx) = self.order.get(cur) {
                    self.history.push(nat_idx);
                }
            }
        }
        self.current_pos = Some(index);
        self.current()
            .cloned()
            .map(QueueActionResult::Play)
            .unwrap_or(QueueActionResult::Stopped)
    }

    pub fn remove_at(&mut self, index: usize) -> QueueActionResult {
        if index >= self.order.len() {
            return self
                .current()
                .cloned()
                .map(QueueActionResult::Play)
                .unwrap_or(QueueActionResult::Stopped);
        }

        let removed_nat = self.order.remove(index);
        let removed_track = self.natural_order.remove(removed_nat);
        if !self.natural_order.iter().any(|t| t.uid == removed_track.uid) {
            self.smart_uids.remove(&removed_track.uid);
        }

        // Shift indices greater than `removed_nat` down by 1.
        for slot in &mut self.order {
            if *slot > removed_nat {
                *slot -= 1;
            }
        }
        self.history.retain(|&idx| idx != removed_nat);
        for hist in &mut self.history {
            if *hist > removed_nat {
                *hist -= 1;
            }
        }

        if self.order.is_empty() {
            self.current_pos = None;
            return QueueActionResult::Stopped;
        }

        match self.current_pos {
            Some(cur) if index < cur => {
                self.current_pos = Some(cur - 1);
            }
            Some(cur) if index == cur => {
                if cur < self.order.len() {
                    self.current_pos = Some(cur);
                } else if self.repeat == RepeatMode::All {
                    self.current_pos = Some(0);
                } else {
                    self.current_pos = None;
                    return QueueActionResult::Stopped;
                }
            }
            _ => {}
        }

        self.current()
            .cloned()
            .map(QueueActionResult::Play)
            .unwrap_or(QueueActionResult::Stopped)
    }

    pub fn reorder(&mut self, from: usize, to: usize) {
        if from == to || from >= self.order.len() || to >= self.order.len() {
            return;
        }
        let item = self.order.remove(from);
        self.order.insert(to, item);

        if let Some(pos) = self.current_pos {
            if pos == from {
                self.current_pos = Some(to);
            } else if from < pos && pos <= to {
                self.current_pos = Some(pos - 1);
            } else if to <= pos && pos < from {
                self.current_pos = Some(pos + 1);
            }
        }
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        self.set_shuffle_mode(if enabled {
            ShuffleMode::Normal
        } else {
            ShuffleMode::Off
        });
    }

    pub fn is_shuffle(&self) -> bool {
        self.shuffle_mode.is_shuffled()
    }

    pub fn shuffle_mode(&self) -> ShuffleMode {
        self.shuffle_mode
    }

    pub fn is_smart_track(&self, uid: &str) -> bool {
        self.smart_uids.contains(uid)
    }

    pub fn smart_uids(&self) -> &HashSet<String> {
        &self.smart_uids
    }

    /// Switches shuffle mode between `Off`, `Normal`, and `Smart`.
    /// Leaving `Smart` cleanly strips all Smart-injected recommendations (preserving the
    /// currently playing track if it happens to be a Smart track so playback never interrupts).
    pub fn set_shuffle_mode(&mut self, mode: ShuffleMode) {
        let prev = self.shuffle_mode;
        if prev == mode {
            return;
        }
        self.shuffle_mode = mode;

        if self.order.is_empty() {
            if !mode.is_smart() {
                self.smart_uids.clear();
            }
            return;
        }

        if prev.is_smart() && !mode.is_smart() {
            self.strip_smart_tracks(true);
        }

        let active_nat = self
            .current_pos
            .and_then(|pos| self.order.get(pos).copied());

        match mode {
            ShuffleMode::Off => {
                self.order = (0..self.natural_order.len()).collect();
                self.current_pos = active_nat;
            }
            ShuffleMode::Normal => {
                if !prev.is_shuffled() {
                    let mut remaining: Vec<usize> = (0..self.natural_order.len())
                        .filter(|&idx| Some(idx) != active_nat)
                        .collect();
                    let mut rng = rand::rng();
                    remaining.shuffle(&mut rng);
                    if let Some(active) = active_nat {
                        self.order = std::iter::once(active).chain(remaining).collect();
                        self.current_pos = Some(0);
                    } else {
                        self.order = remaining;
                    }
                }
            }
            ShuffleMode::Smart => {
                if !prev.is_shuffled() {
                    let mut remaining: Vec<usize> = (0..self.natural_order.len())
                        .filter(|&idx| Some(idx) != active_nat)
                        .collect();
                    let mut rng = rand::rng();
                    remaining.shuffle(&mut rng);
                    if let Some(active) = active_nat {
                        self.order = std::iter::once(active).chain(remaining).collect();
                        self.current_pos = Some(0);
                    } else {
                        self.order = remaining;
                    }
                }
            }
        }
    }

    /// Removes all Smart Shuffle injected tracks from the queue. When `keep_active_if_smart`
    /// is true, the currently playing track is preserved even if it was a Smart track.
    pub fn strip_smart_tracks(&mut self, keep_active_if_smart: bool) {
        if self.smart_uids.is_empty() {
            return;
        }

        let active_nat = self
            .current_pos
            .and_then(|pos| self.order.get(pos).copied());

        let mut new_natural = Vec::with_capacity(self.natural_order.len());
        let mut old_to_new: Vec<Option<usize>> = vec![None; self.natural_order.len()];

        for (old_idx, track) in self.natural_order.drain(..).enumerate() {
            let is_smart = self.smart_uids.contains(&track.uid);
            let keep = !is_smart || (keep_active_if_smart && Some(old_idx) == active_nat);
            if keep {
                let new_idx = new_natural.len();
                old_to_new[old_idx] = Some(new_idx);
                new_natural.push(track);
            }
        }

        self.natural_order = new_natural;
        self.smart_uids
            .retain(|uid| self.natural_order.iter().any(|t| &t.uid == uid));

        let mut new_order = Vec::with_capacity(self.order.len());
        let mut new_current_pos = None;
        for (pos, &old_nat) in self.order.iter().enumerate() {
            if let Some(new_nat) = old_to_new.get(old_nat).copied().flatten() {
                if Some(pos) == self.current_pos {
                    new_current_pos = Some(new_order.len());
                }
                new_order.push(new_nat);
            }
        }
        self.order = new_order;
        self.current_pos = new_current_pos.or_else(|| (!self.order.is_empty()).then_some(0));

        self.history = self
            .history
            .iter()
            .filter_map(|&old_nat| old_to_new.get(old_nat).copied().flatten())
            .collect();
    }

    /// Picks up to `max_seeds` diverse original (non-smart) tracks from the queue to seed
    /// Smart Shuffle recommendations, prioritizing the active track plus distinct artists.
    pub fn smart_seed_tracks(&self, max_seeds: usize) -> Vec<Track> {
        if max_seeds == 0 || self.natural_order.is_empty() {
            return Vec::new();
        }

        let mut seeds = Vec::with_capacity(max_seeds);
        let mut used_uids = HashSet::new();
        let mut used_artists = HashSet::new();

        if let Some(cur) = self.current() {
            if !self.smart_uids.contains(&cur.uid) {
                used_uids.insert(cur.uid.clone());
                used_artists.insert(primary_artist_key(cur));
                seeds.push(cur.clone());
            }
        }

        if seeds.len() >= max_seeds {
            return seeds;
        }

        let mut candidates: Vec<&Track> = self
            .natural_order
            .iter()
            .filter(|t| !self.smart_uids.contains(&t.uid) && !used_uids.contains(&t.uid))
            .collect();
        let mut rng = rand::rng();
        candidates.shuffle(&mut rng);

        // First pass: prefer distinct artists so the mix covers the playlist's full vibe.
        for track in &candidates {
            if seeds.len() >= max_seeds {
                break;
            }
            let artist_key = primary_artist_key(track);
            if used_artists.insert(artist_key) {
                used_uids.insert(track.uid.clone());
                seeds.push((*track).clone());
            }
        }

        // Second pass: fill remaining seed slots if the playlist is single-artist.
        for track in candidates {
            if seeds.len() >= max_seeds {
                break;
            }
            if used_uids.insert(track.uid.clone()) {
                seeds.push(track.clone());
            }
        }

        // Fallback if queue somehow only has smart tracks left: use current track.
        if seeds.is_empty() {
            if let Some(cur) = self.current() {
                seeds.push(cur.clone());
            }
        }

        seeds
    }

    /// Returns true when Smart Shuffle is active and fewer than `min_upcoming_smart`
    /// recommended tracks remain ahead of `current_pos` in the upcoming window.
    pub fn needs_smart_topup(&self, min_upcoming_smart: usize) -> bool {
        if !self.shuffle_mode.is_smart() || self.order.is_empty() {
            return false;
        }
        let start = self.current_pos.map(|p| p + 1).unwrap_or(0);
        let upcoming_smart = self
            .order
            .iter()
            .skip(start)
            .take(15)
            .filter(|&&nat_idx| {
                self.natural_order
                    .get(nat_idx)
                    .is_some_and(|t| self.smart_uids.contains(&t.uid))
            })
            .count();
        upcoming_smart < min_upcoming_smart
    }

    /// Interleaves Smart Shuffle recommendations after every `every_n` original tracks
    /// ahead of `current_pos`, deduplicating by UID & normalized `(title, artist)` and
    /// avoiding consecutive identical artists when alternatives exist.
    pub fn inject_smart_recommendations(
        &mut self,
        recommendations: Vec<Track>,
        every_n: usize,
    ) -> usize {
        if !self.shuffle_mode.is_smart() || self.order.is_empty() || recommendations.is_empty() {
            return 0;
        }

        let interval = every_n.max(1);
        let mut seen_uids: HashSet<String> =
            self.natural_order.iter().map(|t| t.uid.clone()).collect();
        let mut seen_keys: HashSet<String> = self
            .natural_order
            .iter()
            .map(track_identity_key)
            .collect();

        let mut pool: Vec<Track> = Vec::with_capacity(recommendations.len());
        for track in recommendations {
            let key = track_identity_key(&track);
            if seen_uids.insert(track.uid.clone()) && seen_keys.insert(key) {
                pool.push(track);
            }
        }

        if pool.is_empty() {
            return 0;
        }

        let mut inserted = 0usize;
        let mut i = self.current_pos.unwrap_or(0);
        let mut orig_since_smart = 0usize;

        while i < self.order.len() && !pool.is_empty() {
            let cur_nat = self.order[i];
            let (is_smart, prev_artist) = match self.natural_order.get(cur_nat) {
                Some(t) => (self.smart_uids.contains(&t.uid), primary_artist_key(t)),
                None => {
                    i += 1;
                    continue;
                }
            };

            if is_smart {
                orig_since_smart = 0;
                i += 1;
                continue;
            }

            orig_since_smart += 1;
            if orig_since_smart >= interval {
                let next_is_smart = self
                    .order
                    .get(i + 1)
                    .and_then(|&nat| self.natural_order.get(nat))
                    .is_some_and(|t| self.smart_uids.contains(&t.uid));

                if !next_is_smart {
                    let next_artist = self
                        .order
                        .get(i + 1)
                        .and_then(|&nat| self.natural_order.get(nat))
                        .map(primary_artist_key);
                    let pick_idx = pick_diverse_candidate(&pool, &prev_artist, next_artist.as_deref());
                    let chosen = pool.remove(pick_idx);
                    let nat_idx = self.natural_order.len();
                    self.smart_uids.insert(chosen.uid.clone());
                    self.natural_order.push(chosen);
                    self.order.insert(i + 1, nat_idx);
                    inserted += 1;
                    orig_since_smart = 0;
                    i += 2;
                    continue;
                }
            }

            i += 1;
        }

        // Handle short queues (< every_n remaining tracks) so Smart Shuffle still works
        // immediately on a 1-2 song queue or near the end of a playlist.
        if inserted == 0 && !pool.is_empty() {
            let tail_slots = if self.order.len() <= 2 { 3 } else { 1 };
            for _ in 0..tail_slots {
                if pool.is_empty() {
                    break;
                }
                let prev_artist = self
                    .order
                    .last()
                    .and_then(|&nat| self.natural_order.get(nat))
                    .map(primary_artist_key)
                    .unwrap_or_default();
                let pick_idx = pick_diverse_candidate(&pool, &prev_artist, None);
                let chosen = pool.remove(pick_idx);
                let nat_idx = self.natural_order.len();
                self.smart_uids.insert(chosen.uid.clone());
                self.natural_order.push(chosen);
                self.order.push(nat_idx);
                inserted += 1;
            }
        }

        inserted
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        self.repeat
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> QueueActionResult {
        if self.order.is_empty() {
            self.current_pos = None;
            return QueueActionResult::Stopped;
        }

        let Some(pos) = self.current_pos else {
            return QueueActionResult::Stopped;
        };

        if self.repeat == RepeatMode::One {
            return self
                .current()
                .cloned()
                .map(QueueActionResult::Play)
                .unwrap_or(QueueActionResult::Stopped);
        }

        if let Some(&nat_idx) = self.order.get(pos) {
            self.history.push(nat_idx);
        }

        if pos + 1 < self.order.len() {
            self.current_pos = Some(pos + 1);
            self.current()
                .cloned()
                .map(QueueActionResult::Play)
                .unwrap_or(QueueActionResult::Stopped)
        } else if self.repeat == RepeatMode::All {
            self.current_pos = Some(0);
            self.current()
                .cloned()
                .map(QueueActionResult::Play)
                .unwrap_or(QueueActionResult::Stopped)
        } else {
            self.current_pos = None;
            QueueActionResult::Stopped
        }
    }

    pub fn previous(&mut self, elapsed_ms: u64) -> QueueActionResult {
        if self.order.is_empty() {
            self.current_pos = None;
            return QueueActionResult::Stopped;
        }

        if let Some(pos) = self.current_pos {
            if elapsed_ms > 3000 {
                return QueueActionResult::RestartCurrent;
            }

            while let Some(prev_nat) = self.history.pop() {
                if let Some(prev_pos) = self.order.iter().position(|&idx| idx == prev_nat) {
                    self.current_pos = Some(prev_pos);
                    if let Some(track) = self.current() {
                        return QueueActionResult::Play(track.clone());
                    }
                }
            }

            if pos > 0 {
                self.current_pos = Some(pos - 1);
                return self
                    .current()
                    .cloned()
                    .map(QueueActionResult::Play)
                    .unwrap_or(QueueActionResult::Stopped);
            } else if self.repeat == RepeatMode::All {
                self.current_pos = Some(self.order.len() - 1);
                return self
                    .current()
                    .cloned()
                    .map(QueueActionResult::Play)
                    .unwrap_or(QueueActionResult::Stopped);
            }

            QueueActionResult::RestartCurrent
        } else {
            while let Some(prev_nat) = self.history.pop() {
                if let Some(prev_pos) = self.order.iter().position(|&idx| idx == prev_nat) {
                    self.current_pos = Some(prev_pos);
                    if let Some(track) = self.current() {
                        return QueueActionResult::Play(track.clone());
                    }
                }
            }
            QueueActionResult::Stopped
        }
    }

    pub fn current(&self) -> Option<&Track> {
        self.current_pos
            .and_then(|p| self.order.get(p))
            .and_then(|&idx| self.natural_order.get(idx))
    }

    /// Peeks at the next track that will play after the current track without advancing the queue.
    pub fn peek_next(&self) -> Option<&Track> {
        let pos = self.current_pos?;
        if self.order.is_empty() {
            return None;
        }
        let next_pos = if self.repeat == RepeatMode::One {
            pos
        } else if pos + 1 < self.order.len() {
            pos + 1
        } else if self.repeat == RepeatMode::All {
            0
        } else {
            return None;
        };
        self.order
            .get(next_pos)
            .and_then(|&idx| self.natural_order.get(idx))
    }

    pub fn current_pos(&self) -> Option<usize> {
        self.current_pos
    }

    pub fn active_list(&self) -> Vec<&Track> {
        self.order
            .iter()
            .filter_map(|&idx| self.natural_order.get(idx))
            .collect()
    }

    pub fn clear(&mut self) {
        self.natural_order.clear();
        self.order.clear();
        self.current_pos = None;
        self.history.clear();
        self.smart_uids.clear();
    }

    pub fn to_snapshot(&self) -> QueueSnapshot {
        let mut smart_uids: Vec<String> = self.smart_uids.iter().cloned().collect();
        smart_uids.sort();
        QueueSnapshot {
            natural_order: self.natural_order.clone(),
            order: self.order.clone(),
            current_pos: self.current_pos,
            history: self.history.clone(),
            shuffle: self.shuffle_mode.is_shuffled(),
            shuffle_mode: Some(self.shuffle_mode),
            smart_uids,
            repeat: self.repeat,
        }
    }

    pub fn from_snapshot(snapshot: QueueSnapshot) -> Self {
        let len = snapshot.natural_order.len();
        let mut order: Vec<usize> = snapshot
            .order
            .into_iter()
            .filter(|&idx| idx < len)
            .collect();
        if order.len() != len {
            order = (0..len).collect();
        }
        let current_pos = snapshot.current_pos.filter(|&p| p < order.len());
        let history = snapshot
            .history
            .into_iter()
            .filter(|&idx| idx < len)
            .collect();
        let shuffle_mode = snapshot.shuffle_mode.unwrap_or(if snapshot.shuffle {
            ShuffleMode::Normal
        } else {
            ShuffleMode::Off
        });
        let valid_uids: HashSet<&str> = snapshot
            .natural_order
            .iter()
            .map(|t| t.uid.as_str())
            .collect();
        let smart_uids: HashSet<String> = snapshot
            .smart_uids
            .into_iter()
            .filter(|uid| valid_uids.contains(uid.as_str()))
            .collect();

        Self {
            natural_order: snapshot.natural_order,
            order,
            current_pos,
            history,
            shuffle_mode,
            smart_uids,
            repeat: snapshot.repeat,
        }
    }
}

fn pick_diverse_candidate(
    pool: &[Track],
    prev_artist: &str,
    next_artist: Option<&str>,
) -> usize {
    if let Some(pos) = pool.iter().position(|t| {
        let a = primary_artist_key(t);
        a != prev_artist && next_artist != Some(a.as_str())
    }) {
        return pos;
    }
    if let Some(pos) = pool.iter().position(|t| primary_artist_key(t) != prev_artist) {
        return pos;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TrackSource;
    use std::path::PathBuf;

    fn make_track(source: TrackSource, title: &str) -> Track {
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.to_string(),
            artists: vec!["Artist".to_string()],
            album: Some("Album".to_string()),
            duration_ms: 180_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    fn sample_mixed_tracks() -> Vec<Track> {
        vec![
            make_track(TrackSource::Spotify { id: "sp1".into() }, "Spotify One"),
            make_track(
                TrackSource::YouTubeMusic {
                    video_id: "yt1".into(),
                },
                "YouTube One",
            ),
            make_track(
                TrackSource::Local {
                    path: PathBuf::from(r"D:\Music\local1.flac"),
                },
                "Local One",
            ),
            make_track(TrackSource::Spotify { id: "sp2".into() }, "Spotify Two"),
        ]
    }

    #[test]
    fn mixes_tracks_from_all_sources_and_preserves_order() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        let active = engine.set_tracks(tracks.clone(), 1).unwrap();
        assert_eq!(active.uid, tracks[1].uid);

        let uids: Vec<&str> = engine.active_list().iter().map(|t| t.uid.as_str()).collect();
        assert_eq!(
            uids,
            vec![
                tracks[0].uid.as_str(),
                tracks[1].uid.as_str(),
                tracks[2].uid.as_str(),
                tracks[3].uid.as_str(),
            ]
        );
    }

    #[test]
    fn toggling_shuffle_off_keeps_active_track_and_restores_natural_order() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        engine.set_tracks(tracks.clone(), 2);
        assert_eq!(engine.current().unwrap().uid, tracks[2].uid);

        engine.set_shuffle(true);
        assert_eq!(engine.current().unwrap().uid, tracks[2].uid);
        assert_eq!(engine.active_list().len(), 4);

        engine.set_shuffle(false);
        assert_eq!(engine.current().unwrap().uid, tracks[2].uid);
        assert_eq!(engine.current_pos(), Some(2));
        let uids: Vec<&str> = engine.active_list().iter().map(|t| t.uid.as_str()).collect();
        assert_eq!(
            uids,
            vec![
                tracks[0].uid.as_str(),
                tracks[1].uid.as_str(),
                tracks[2].uid.as_str(),
                tracks[3].uid.as_str(),
            ]
        );
    }

    #[test]
    fn previous_restarts_over_3000ms_and_steps_back_history_under_3000ms() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        engine.set_tracks(tracks.clone(), 0);
        assert_eq!(engine.next(), QueueActionResult::Play(tracks[1].clone()));
        assert_eq!(engine.next(), QueueActionResult::Play(tracks[2].clone()));

        assert_eq!(engine.previous(3001), QueueActionResult::RestartCurrent);
        assert_eq!(engine.current().unwrap().uid, tracks[2].uid);

        assert_eq!(
            engine.previous(3000),
            QueueActionResult::Play(tracks[1].clone())
        );
        assert_eq!(
            engine.previous(1500),
            QueueActionResult::Play(tracks[0].clone())
        );
    }

    #[test]
    fn repeat_one_loops_current_and_repeat_all_wraps_around() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        engine.set_tracks(tracks.clone(), 3);

        engine.set_repeat(RepeatMode::One);
        assert_eq!(engine.next(), QueueActionResult::Play(tracks[3].clone()));
        assert_eq!(engine.next(), QueueActionResult::Play(tracks[3].clone()));

        engine.set_repeat(RepeatMode::All);
        assert_eq!(engine.next(), QueueActionResult::Play(tracks[0].clone()));

        engine.set_tracks(tracks.clone(), 3);
        engine.set_repeat(RepeatMode::Off);
        assert_eq!(engine.next(), QueueActionResult::Stopped);
    }

    #[test]
    fn removing_active_track_advances_or_stops_when_empty() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        engine.set_tracks(tracks.clone(), 1);

        assert_eq!(
            engine.remove_at(1),
            QueueActionResult::Play(tracks[2].clone())
        );
        assert_eq!(engine.active_list().len(), 3);

        let mut single = QueueEngine::new();
        single.set_tracks(vec![tracks[0].clone()], 0);
        assert_eq!(single.remove_at(0), QueueActionResult::Stopped);
        assert!(single.active_list().is_empty());
        assert!(single.current().is_none());
    }

    #[test]
    fn play_next_inserts_immediately_after_current_track() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        engine.set_tracks(tracks[0..3].to_vec(), 0);
        engine.play_next(tracks[3].clone());

        assert_eq!(engine.next(), QueueActionResult::Play(tracks[3].clone()));
        assert_eq!(engine.next(), QueueActionResult::Play(tracks[1].clone()));
    }

    #[test]
    fn play_next_and_add_to_queue_initialize_empty_queue() {
        let tracks = sample_mixed_tracks();

        let mut q1 = QueueEngine::new();
        q1.add_to_queue(tracks[0].clone());
        assert_eq!(q1.current().map(|t| t.uid.as_str()), Some(tracks[0].uid.as_str()));

        let mut q2 = QueueEngine::new();
        q2.play_next(tracks[1].clone());
        assert_eq!(q2.current().map(|t| t.uid.as_str()), Some(tracks[1].uid.as_str()));
    }

    #[test]
    fn snapshot_round_trip_restores_exact_position_and_modes() {
        let mut engine = QueueEngine::new();
        let tracks = sample_mixed_tracks();
        engine.set_tracks(tracks.clone(), 1);
        engine.set_repeat(RepeatMode::All);
        engine.set_shuffle(true);
        let next_res = engine.next();
        let expected_uid = match next_res {
            QueueActionResult::Play(t) => t.uid,
            _ => panic!("expected Play"),
        };

        let snapshot = engine.to_snapshot();
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: QueueSnapshot = serde_json::from_str(&json).unwrap();
        let mut restored = QueueEngine::from_snapshot(decoded);

        assert_eq!(restored.current().unwrap().uid, expected_uid);
        assert!(restored.is_shuffle());
        assert_eq!(restored.repeat_mode(), RepeatMode::All);
        assert_eq!(
            restored.previous(1000),
            QueueActionResult::Play(tracks[1].clone())
        );
    }

    fn make_artist_track(id: &str, title: &str, artist: &str) -> Track {
        let source = TrackSource::YouTubeMusic {
            video_id: id.to_string(),
        };
        Track {
            uid: source.canonical_uid(),
            source,
            title: title.to_string(),
            artists: vec![artist.to_string()],
            album: Some("Album".to_string()),
            duration_ms: 200_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    #[test]
    fn smart_shuffle_interleaves_every_three_original_tracks_and_dedups() {
        let mut engine = QueueEngine::new();
        let originals = vec![
            make_artist_track("orig1", "Song One", "Artist A"),
            make_artist_track("orig2", "Song Two", "Artist B"),
            make_artist_track("orig3", "Song Three", "Artist C"),
            make_artist_track("orig4", "Song Four", "Artist D"),
            make_artist_track("orig5", "Song Five", "Artist E"),
            make_artist_track("orig6", "Song Six", "Artist F"),
        ];
        engine.set_tracks(originals, 0);
        engine.set_shuffle_mode(ShuffleMode::Smart);

        let recs = vec![
            // Duplicate by normalized title+artist (Spotify-style suffix) must be skipped
            make_artist_track("dup_yt", "Song One (Official Video)", "Artist A"),
            make_artist_track("rec1", "Fresh Rec 1", "Artist X"),
            make_artist_track("rec2", "Fresh Rec 2", "Artist Y"),
        ];
        let inserted = engine.inject_smart_recommendations(recs, 3);
        assert_eq!(inserted, 2);

        let list = engine.active_list();
        assert_eq!(list.len(), 8);
        // Pattern from current_pos(0): O, O, O, S, O, O, O, S
        assert!(!engine.is_smart_track(&list[0].uid));
        assert!(!engine.is_smart_track(&list[1].uid));
        assert!(!engine.is_smart_track(&list[2].uid));
        assert!(engine.is_smart_track(&list[3].uid));
        assert!(!engine.is_smart_track(&list[4].uid));
        assert!(!engine.is_smart_track(&list[5].uid));
        assert!(!engine.is_smart_track(&list[6].uid));
        assert!(engine.is_smart_track(&list[7].uid));
    }

    #[test]
    fn leaving_smart_shuffle_strips_injected_tracks_without_breaking_playback() {
        let mut engine = QueueEngine::new();
        let originals = vec![
            make_artist_track("o1", "One", "A"),
            make_artist_track("o2", "Two", "B"),
            make_artist_track("o3", "Three", "C"),
            make_artist_track("o4", "Four", "D"),
        ];
        engine.set_tracks(originals, 0);
        engine.set_shuffle_mode(ShuffleMode::Smart);
        let inserted = engine.inject_smart_recommendations(
            vec![make_artist_track("r1", "Rec One", "Z")],
            3,
        );
        assert_eq!(inserted, 1);
        assert_eq!(engine.active_list().len(), 5);

        // Turn off while playing original track -> all smart tracks removed, natural order restored
        engine.set_shuffle_mode(ShuffleMode::Off);
        assert_eq!(engine.active_list().len(), 4);
        assert!(engine.smart_uids().is_empty());
        assert_eq!(engine.current().unwrap().uid, "ytm:o1");
    }

    #[test]
    fn smart_shuffle_handles_short_queue_and_topup_check() {
        let mut engine = QueueEngine::new();
        engine.set_tracks(vec![make_artist_track("o1", "Solo Song", "Artist A")], 0);
        engine.set_shuffle_mode(ShuffleMode::Smart);
        assert!(engine.needs_smart_topup(2));

        let inserted = engine.inject_smart_recommendations(
            vec![
                make_artist_track("r1", "Rec 1", "B"),
                make_artist_track("r2", "Rec 2", "C"),
                make_artist_track("r3", "Rec 3", "D"),
            ],
            3,
        );
        assert_eq!(inserted, 3);
        assert!(!engine.needs_smart_topup(2));
        assert_eq!(engine.active_list().len(), 4);
    }

    #[test]
    fn track_identity_key_matches_spotify_and_ytm_variants() {
        let sp = Track {
            uid: "spotify:123".into(),
            source: TrackSource::Spotify { id: "123".into() },
            title: "Glimpse of Us".into(),
            artists: vec!["Joji".into()],
            album: None,
            duration_ms: 233_000,
            artwork_ref: None,
            is_liked: false,
        };
        let ytm = make_artist_track("vid99", "Glimpse of Us (Official Video)", "Joji");
        assert_eq!(track_identity_key(&sp), track_identity_key(&ytm));
    }
}
