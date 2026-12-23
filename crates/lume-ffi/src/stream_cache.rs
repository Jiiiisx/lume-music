use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lume_core::AudioQuality;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;

use crate::mp4_fix::patch_fmp4_moov_durations_in_place;

/// Default on-disk LRU budget for streamed audio cache on mobile (250 MiB ≈ 55–110 songs).
/// Stored strictly inside `cache_dir` — completely isolated from permanent `offline_dir` downloads.
pub const DEFAULT_MOBILE_STREAM_CACHE_MAX_BYTES: u64 = 250 * 1024 * 1024;

/// Initial chunk size fetched from upstream CDN (64 KiB) so ISO-BMFF `ftyp`/`moov` headers
/// arrive in a single RTT and `AVPlayer` starts playback immediately.
const PROXY_INITIAL_CHUNK_BYTES: u64 = 64 * 1024;

/// Demand-driven upstream chunk sizes per quality tier to balance YouTube Range speed against
/// wasted bytes when skipping tracks early on cellular connections.
const PROXY_FETCH_CHUNK_LOW_BYTES: u64 = 128 * 1024;
const PROXY_FETCH_CHUNK_STANDARD_BYTES: u64 = 192 * 1024;
const PROXY_FETCH_CHUNK_HIGH_BYTES: u64 = 256 * 1024;

/// Initial full-speed burst allowance (bytes) before read-ahead pacing kicks in (~25-40s of audio).
const PACE_BURST_LOW_BYTES: u64 = 256 * 1024;
const PACE_BURST_STANDARD_BYTES: u64 = 512 * 1024;
const PACE_BURST_HIGH_BYTES: u64 = 768 * 1024;

/// Steady-state upstream fetch rate (~2.7x-4x real-time bitrate) after initial burst:
/// plenty of headroom for jittery mobile networks while preventing `AVPlayer` from downloading
/// 100% of a song over `127.0.0.1` within the first 2 seconds when the user might skip.
const PACE_RATE_LOW_BPS: u64 = 24 * 1024;
const PACE_RATE_STANDARD_BPS: u64 = 44 * 1024;
const PACE_RATE_HIGH_BPS: u64 = 88 * 1024;

/// Socket write granularity (32 KiB) so TCP backpressure immediately halts upstream fetches
/// when `AVPlayer` pauses or closes the stream.
const SOCKET_WRITE_SLICE_BYTES: usize = 32 * 1024;

/// Maximum concurrent/recent proxy sessions kept alive in memory.
const MAX_PROXY_SESSIONS: usize = 12;

#[derive(Debug, Clone, Copy)]
struct StreamPacingProfile {
    chunk_bytes: u64,
    burst_bytes: u64,
    steady_bytes_per_sec: u64,
}

impl StreamPacingProfile {
    fn for_quality(quality: AudioQuality) -> Self {
        match quality {
            AudioQuality::Low => Self {
                chunk_bytes: PROXY_FETCH_CHUNK_LOW_BYTES,
                burst_bytes: PACE_BURST_LOW_BYTES,
                steady_bytes_per_sec: PACE_RATE_LOW_BPS,
            },
            AudioQuality::Standard => Self {
                chunk_bytes: PROXY_FETCH_CHUNK_STANDARD_BYTES,
                burst_bytes: PACE_BURST_STANDARD_BYTES,
                steady_bytes_per_sec: PACE_RATE_STANDARD_BPS,
            },
            AudioQuality::High => Self {
                chunk_bytes: PROXY_FETCH_CHUNK_HIGH_BYTES,
                burst_bytes: PACE_BURST_HIGH_BYTES,
                steady_bytes_per_sec: PACE_RATE_HIGH_BPS,
            },
        }
    }
}

struct PaceState {
    anchor_time: Instant,
    fetched_since_anchor: u64,
    last_fetched_end: u64,
}

impl PaceState {
    fn new() -> Self {
        Self {
            anchor_time: Instant::now(),
            fetched_since_anchor: 0,
            last_fetched_end: 0,
        }
    }

    /// Computes how long to wait before issuing the next upstream fetch at `pos`.
    /// Resets the burst window automatically on large forward seeks so scrubbing stays instant.
    fn delay_before_fetch(&mut self, pos: u64, profile: StreamPacingProfile) -> Duration {
        let now = Instant::now();
        // Forward seek beyond 2 chunks ahead of last fetch: grant a fresh burst for instant seek.
        if pos > self.last_fetched_end.saturating_add(profile.chunk_bytes * 2) {
            self.anchor_time = now;
            self.fetched_since_anchor = 0;
            return Duration::ZERO;
        }
        if self.fetched_since_anchor < profile.burst_bytes || profile.steady_bytes_per_sec == 0 {
            return Duration::ZERO;
        }
        let elapsed_s = now.saturating_duration_since(self.anchor_time).as_secs_f64();
        let allowed =
            profile.burst_bytes as f64 + elapsed_s * (profile.steady_bytes_per_sec as f64);
        let excess = (self.fetched_since_anchor as f64) - allowed;
        if excess <= 0.0 {
            Duration::ZERO
        } else {
            let secs = (excess / profile.steady_bytes_per_sec as f64).min(6.0);
            Duration::from_secs_f64(secs)
        }
    }

    fn record_fetched(&mut self, end_offset: u64, fetched_bytes: u64) {
        self.fetched_since_anchor = self.fetched_since_anchor.saturating_add(fetched_bytes);
        if end_offset > self.last_fetched_end {
            self.last_fetched_end = end_offset;
        }
    }
}

const VISIONOS_PROXY_UA: &str =
    "com.google.ios.youtube/0.1 (RealityDevice14,1; U; CPU OS 17_0 like Mac OS X; en_US)";

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamCacheStatsDto {
    pub track_count: usize,
    pub total_bytes: u64,
    pub max_bytes: u64,
}

pub fn stream_cache_key(track_uid: &str, quality: AudioQuality) -> String {
    format!("{}@{}", track_uid.trim(), quality.as_key())
}

fn fnv1a_64_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in input.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Bounded on-disk LRU cache for completed mobile audio streams (`<cache_dir>/stream_audio/`).
#[derive(Debug)]
pub struct MobileAudioStreamCache {
    cache_dir: PathBuf,
    max_disk_bytes: u64,
    disk_sizes: HashMap<String, u64>,
    disk_lru: VecDeque<String>,
    total_disk_bytes: u64,
}

impl MobileAudioStreamCache {
    pub fn new(cache_dir: PathBuf, max_disk_bytes: u64) -> Self {
        let _ = std::fs::create_dir_all(&cache_dir);
        let mut cache = Self {
            cache_dir,
            max_disk_bytes,
            disk_sizes: HashMap::new(),
            disk_lru: VecDeque::new(),
            total_disk_bytes: 0,
        };
        cache.hydrate_from_disk();
        cache
    }

    pub fn stats(&self) -> StreamCacheStatsDto {
        StreamCacheStatsDto {
            track_count: self.disk_sizes.len(),
            total_bytes: self.total_disk_bytes,
            max_bytes: self.max_disk_bytes,
        }
    }

    fn file_path_for_stem(&self, stem: &str) -> PathBuf {
        self.cache_dir.join(format!("{stem}.m4a"))
    }

    fn hydrate_from_disk(&mut self) {
        let Ok(entries) = std::fs::read_dir(&self.cache_dir) else {
            return;
        };
        let mut files: Vec<(String, u64, SystemTime)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("staging") => {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                Some("m4a") => {}
                _ => continue,
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((stem.to_string(), meta.len(), mtime));
            }
        }
        files.sort_by_key(|(_, _, t)| *t);
        for (stem, len, _) in files {
            self.disk_sizes.insert(stem.clone(), len);
            self.disk_lru.push_back(stem);
            self.total_disk_bytes = self.total_disk_bytes.saturating_add(len);
        }
        self.evict_if_needed(None);
    }

    fn touch_stem(&mut self, stem: &str) {
        self.disk_lru.retain(|k| k != stem);
        self.disk_lru.push_back(stem.to_string());
    }

    pub fn get_path(&mut self, track_uid: &str, quality: AudioQuality) -> Option<PathBuf> {
        let key = stream_cache_key(track_uid, quality);
        let stem = fnv1a_64_hex(&key);
        let path = self.file_path_for_stem(&stem);
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            self.remove_stem(&stem);
            return None;
        }
        if !self.disk_sizes.contains_key(&stem) {
            let len = meta.len();
            self.disk_sizes.insert(stem.clone(), len);
            self.total_disk_bytes = self.total_disk_bytes.saturating_add(len);
        }
        self.touch_stem(&stem);
        Some(path)
    }

    /// Resolves a cached audio file for playback while avoiding redundant downloads across
    /// Wi-Fi <-> Cellular quality switches:
    /// - `Low` (Data Saver) reuses any already-cached tier (`Low` -> `Standard` -> `High`) for 0 bytes.
    /// - `Standard` reuses `Standard` -> `High`.
    /// - `High` requires `High`.
    pub fn get_path_for_playback(
        &mut self,
        track_uid: &str,
        requested: AudioQuality,
    ) -> Option<PathBuf> {
        let candidates: &[AudioQuality] = match requested {
            AudioQuality::Low => &[AudioQuality::Low, AudioQuality::Standard, AudioQuality::High],
            AudioQuality::Standard => &[AudioQuality::Standard, AudioQuality::High],
            AudioQuality::High => &[AudioQuality::High],
        };
        for &q in candidates {
            if let Some(path) = self.get_path(track_uid, q) {
                return Some(path);
            }
        }
        None
    }

    pub fn promote_from_file(&mut self, cache_key: &str, src_path: &Path) -> io::Result<PathBuf> {
        if self.max_disk_bytes == 0 {
            return Err(io::Error::other("stream cache disabled"));
        }
        let meta = std::fs::metadata(src_path)?;
        let len = meta.len();
        if !meta.is_file() || len == 0 || len > self.max_disk_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source stream file empty or exceeds cache budget",
            ));
        }
        std::fs::create_dir_all(&self.cache_dir)?;

        let stem = fnv1a_64_hex(cache_key);
        let final_path = self.file_path_for_stem(&stem);
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_path = self.cache_dir.join(format!("{stem}-{seq}.staging"));

        std::fs::copy(src_path, &staging_path)?;
        if let Err(err) = std::fs::rename(&staging_path, &final_path) {
            let _ = std::fs::remove_file(&staging_path);
            if final_path.is_file() {
                self.touch_stem(&stem);
                return Ok(final_path);
            }
            return Err(err);
        }

        if let Some(prev_size) = self.disk_sizes.remove(&stem) {
            self.total_disk_bytes = self.total_disk_bytes.saturating_sub(prev_size);
        }
        self.disk_sizes.insert(stem.clone(), len);
        self.total_disk_bytes = self.total_disk_bytes.saturating_add(len);
        self.touch_stem(&stem);
        self.evict_if_needed(Some(&stem));
        Ok(final_path)
    }

    pub fn evict_track_uid(&mut self, track_uid: &str) {
        for q in [AudioQuality::Low, AudioQuality::Standard, AudioQuality::High] {
            let key = stream_cache_key(track_uid, q);
            let stem = fnv1a_64_hex(&key);
            self.remove_stem(&stem);
        }
    }

    pub fn clear(&mut self) {
        let stems: Vec<String> = self.disk_lru.drain(..).collect();
        self.disk_sizes.clear();
        self.total_disk_bytes = 0;
        for stem in stems {
            let _ = std::fs::remove_file(self.file_path_for_stem(&stem));
        }
    }

    fn remove_stem(&mut self, stem: &str) {
        self.disk_lru.retain(|k| k != stem);
        if let Some(size) = self.disk_sizes.remove(stem) {
            self.total_disk_bytes = self.total_disk_bytes.saturating_sub(size);
        }
        let _ = std::fs::remove_file(self.file_path_for_stem(stem));
    }

    fn evict_if_needed(&mut self, protected_stem: Option<&str>) {
        while self.total_disk_bytes > self.max_disk_bytes {
            let victim_idx = self
                .disk_lru
                .iter()
                .position(|k| Some(k.as_str()) != protected_stem);
            let Some(idx) = victim_idx else {
                break;
            };
            let Some(victim) = self.disk_lru.remove(idx) else {
                break;
            };
            if let Some(size) = self.disk_sizes.remove(&victim) {
                self.total_disk_bytes = self.total_disk_bytes.saturating_sub(size);
            }
            let _ = std::fs::remove_file(self.file_path_for_stem(&victim));
        }
    }
}

/// Inserts half-open byte interval `[start, end)` into a sorted, coalesced interval list.
fn merge_range(ranges: &mut Vec<(u64, u64)>, start: u64, end: u64) {
    if start >= end {
        return;
    }
    ranges.push((start, end));
    ranges.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges.drain(..) {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    *ranges = merged;
}

/// Returns the end offset of a cached span starting at or before `pos`, or `None` if `pos` is missing.
fn cached_end_at(ranges: &[(u64, u64)], pos: u64) -> Option<u64> {
    for &(s, e) in ranges {
        if pos >= s && pos < e {
            return Some(e);
        }
        if s > pos {
            break;
        }
    }
    None
}

/// Returns the start offset of the first cached interval strictly after `pos` (so we never re-fetch
/// bytes already present on disk).
fn next_cached_start_after(ranges: &[(u64, u64)], pos: u64) -> Option<u64> {
    ranges.iter().find(|&&(s, _)| s > pos).map(|&(s, _)| s)
}

fn is_fully_cached(ranges: &[(u64, u64)], total_bytes: u64) -> bool {
    total_bytes > 0 && ranges.len() == 1 && ranges[0].0 == 0 && ranges[0].1 >= total_bytes
}

fn parse_url_clen(url: &str) -> Option<u64> {
    let parsed = reqwest::Url::parse(url).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "clen" {
            if let Ok(n) = v.parse::<u64>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn parse_content_range_total(header_val: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let text = header_val?.to_str().ok()?;
    let total_str = text.rsplit('/').next()?;
    total_str.trim().parse::<u64>().ok()
}

/// Parses an HTTP `Range: bytes=...` header into `(start, Option<end_inclusive>)`.
fn parse_http_range_header(raw: &str) -> Option<(u64, Option<u64>)> {
    let spec = raw.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = if end_s.trim().is_empty() {
        None
    } else {
        Some(end_s.trim().parse::<u64>().ok()?)
    };
    Some((start, end))
}

struct ProxySession {
    cache_key: String,
    remote_url: Mutex<String>,
    tmp_path: PathBuf,
    total_bytes: AtomicU64,
    mime_type: Mutex<String>,
    ranges: Mutex<Vec<(u64, u64)>>,
    fetch_lock: tokio::sync::Mutex<()>,
    promoted: AtomicBool,
    pacing: StreamPacingProfile,
    pace_state: Mutex<PaceState>,
}

impl Drop for ProxySession {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp_path);
    }
}

/// Local loopback (`127.0.0.1`) HTTP Range-streaming proxy for iOS `AVPlayer`.
///
/// Sits between `AVPlayer` and upstream YouTube CDN URLs to:
/// 1. Fetch upstream audio strictly on demand in bounded `256 KiB` `Range` chunks (halting immediately
///    when `AVPlayer` closes/skips a track, and bypassing YouTube's plain-GET throttle).
/// 2. Deduplicate overlapping `Range` probes (`bytes=0-1`, `bytes=0-65535`, etc.) via a local temp file.
/// 3. Atomically promote completed streams into `MobileAudioStreamCache` so replays use 0 network bytes.
pub struct LocalStreamProxy {
    port: u16,
    sessions: Arc<Mutex<HashMap<String, Arc<ProxySession>>>>,
    session_order: Arc<Mutex<VecDeque<String>>>,
    cache: Arc<Mutex<MobileAudioStreamCache>>,
    tmp_dir: PathBuf,
}

impl LocalStreamProxy {
    pub fn start(
        rt_handle: &Handle,
        http: reqwest::Client,
        cache: Arc<Mutex<MobileAudioStreamCache>>,
        tmp_dir: PathBuf,
    ) -> io::Result<Self> {
        let _ = std::fs::create_dir_all(&tmp_dir);
        cleanup_stale_proxy_tmp_files(&tmp_dir);

        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std_listener.set_nonblocking(true)?;
        let port = std_listener.local_addr()?.port();

        let sessions: Arc<Mutex<HashMap<String, Arc<ProxySession>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let session_order: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let sessions_bg = Arc::clone(&sessions);
        let cache_bg = Arc::clone(&cache);
        let listener = {
            let _guard = rt_handle.enter();
            TcpListener::from_std(std_listener)?
        };

        rt_handle.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let sessions_conn = Arc::clone(&sessions_bg);
                let cache_conn = Arc::clone(&cache_bg);
                let http_conn = http.clone();
                tokio::spawn(async move {
                    let _ = handle_proxy_connection(stream, sessions_conn, cache_conn, http_conn).await;
                });
            }
        });

        Ok(Self {
            port,
            sessions,
            session_order,
            cache,
            tmp_dir,
        })
    }

    /// Registers a remote stream URL and returns a local loopback URI (`http://127.0.0.1:<port>/stream/<token>.m4a`).
    /// If a live session already exists for the same `(track_uid, quality)`, refreshes its upstream
    /// URL and reuses its already-downloaded partial chunks so replays/resumes avoid re-downloading.
    pub fn register_stream(
        &self,
        track_uid: &str,
        quality: AudioQuality,
        remote_url: String,
    ) -> String {
        let cache_key = stream_cache_key(track_uid, quality);
        let total_hint = parse_url_clen(&remote_url).unwrap_or(0);

        if let (Ok(mut map), Ok(mut order)) = (self.sessions.lock(), self.session_order.lock()) {
            if let Some((existing_tok, existing_sess)) =
                map.iter().find(|(_, s)| s.cache_key == cache_key)
            {
                let reuse_tok = existing_tok.clone();
                if let Ok(mut u) = existing_sess.remote_url.lock() {
                    *u = remote_url;
                }
                if total_hint > 0 && existing_sess.total_bytes.load(Ordering::Acquire) == 0 {
                    existing_sess.total_bytes.store(total_hint, Ordering::Release);
                }
                if let Ok(mut ps) = existing_sess.pace_state.lock() {
                    *ps = PaceState::new();
                }
                order.retain(|t| t != &reuse_tok);
                order.push_back(reuse_tok.clone());
                return format!("http://127.0.0.1:{}/stream/{reuse_tok}.m4a", self.port);
            }

            let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
            let token = format!("s{seq}_{}", &fnv1a_64_hex(&cache_key)[..8]);
            let tmp_path = self.tmp_dir.join(format!("proxy-{token}.tmp"));

            let session = Arc::new(ProxySession {
                cache_key,
                remote_url: Mutex::new(remote_url),
                tmp_path,
                total_bytes: AtomicU64::new(total_hint),
                mime_type: Mutex::new("audio/mp4".to_string()),
                ranges: Mutex::new(Vec::new()),
                fetch_lock: tokio::sync::Mutex::new(()),
                promoted: AtomicBool::new(false),
                pacing: StreamPacingProfile::for_quality(quality),
                pace_state: Mutex::new(PaceState::new()),
            });

            map.insert(token.clone(), session);
            order.push_back(token.clone());
            while order.len() > MAX_PROXY_SESSIONS {
                if let Some(old_tok) = order.pop_front() {
                    map.remove(&old_tok);
                }
            }
            return format!("http://127.0.0.1:{}/stream/{token}.m4a", self.port);
        }

        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let token = format!("s{seq}_{}", &fnv1a_64_hex(&cache_key)[..8]);
        format!("http://127.0.0.1:{}/stream/{token}.m4a", self.port)
    }

    pub fn invalidate_track(&self, track_uid: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.evict_track_uid(track_uid);
        }
        let prefix = format!("{}@", track_uid.trim());
        if let (Ok(mut map), Ok(mut order)) = (self.sessions.lock(), self.session_order.lock()) {
            map.retain(|_, s| !s.cache_key.starts_with(&prefix));
            order.retain(|tok| map.contains_key(tok));
        }
    }
}

fn cleanup_stale_proxy_tmp_files(tmp_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(tmp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with("proxy-") && name.ends_with(".tmp") {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

fn write_chunk_to_file(path: &Path, offset: u64, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(bytes)?;
    Ok(())
}

fn read_chunk_from_file(path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

async fn fetch_upstream_range(
    http: &reqwest::Client,
    session: &Arc<ProxySession>,
    cache: &Arc<Mutex<MobileAudioStreamCache>>,
    start: u64,
    desired_len: u64,
) -> Result<u64, String> {
    let _guard = session.fetch_lock.lock().await;

    // Re-check if another concurrent AVPlayer connection already fetched `start`.
    if let Ok(ranges) = session.ranges.lock() {
        if let Some(avail_end) = cached_end_at(&ranges, start) {
            return Ok(avail_end - start);
        }
    }

    let known_total = session.total_bytes.load(Ordering::Acquire);
    let mut max_len = desired_len.max(1);
    if known_total > 0 {
        if start >= known_total {
            return Ok(0);
        }
        max_len = max_len.min(known_total - start);
    }
    if let Ok(ranges) = session.ranges.lock() {
        if let Some(next_start) = next_cached_start_after(&ranges, start) {
            max_len = max_len.min(next_start - start);
        }
    }
    if max_len == 0 {
        return Ok(0);
    }

    let end_inclusive = start + max_len - 1;
    let range_hdr = format!("bytes={start}-{end_inclusive}");
    let remote_url = session
        .remote_url
        .lock()
        .map(|u| u.clone())
        .unwrap_or_default();

    let mut last_err = String::new();
    for attempt in 0..2_u32 {
        let req = http
            .get(&remote_url)
            .header(reqwest::header::USER_AGENT, VISIONOS_PROXY_UA)
            .header(reqwest::header::RANGE, &range_hdr);

        match tokio::time::timeout(Duration::from_secs(15), req.send()).await {
            Ok(Ok(resp)) => {
                let status = resp.status();
                if !status.is_success() && status != reqwest::StatusCode::PARTIAL_CONTENT {
                    last_err = format!("upstream HTTP {}", status.as_u16());
                    if status.as_u16() == 403 || status.as_u16() == 416 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250 * (attempt as u64 + 1))).await;
                    continue;
                }

                let parsed_total =
                    parse_content_range_total(resp.headers().get(reqwest::header::CONTENT_RANGE))
                        .or_else(|| {
                            if status == reqwest::StatusCode::OK {
                                resp.content_length()
                            } else {
                                None
                            }
                        });
                if let Some(t) = parsed_total.filter(|&t| t > 0) {
                    session.total_bytes.store(t, Ordering::Release);
                }

                if let Some(ct) = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.split(';').next())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Ok(mut mime) = session.mime_type.lock() {
                        *mime = ct.to_string();
                    }
                }

                match tokio::time::timeout(Duration::from_secs(20), resp.bytes()).await {
                    Ok(Ok(bytes)) => {
                        if bytes.is_empty() {
                            return Ok(0);
                        }
                        let write_offset = if status == reqwest::StatusCode::OK {
                            0
                        } else {
                            start
                        };
                        let bytes_len = bytes.len() as u64;
                        let tmp_path = session.tmp_path.clone();
                        let mut bytes_vec = bytes.to_vec();
                        if write_offset == 0 {
                            // Fix YouTube DASH fMP4 `moov` durations in place so Apple AVPlayer
                            // and the iOS Lock Screen show the true duration instead of 2x.
                            patch_fmp4_moov_durations_in_place(&mut bytes_vec);
                        }
                        tokio::task::spawn_blocking(move || {
                            write_chunk_to_file(&tmp_path, write_offset, &bytes_vec)
                        })
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?;

                        if let Ok(mut ps) = session.pace_state.lock() {
                            ps.record_fetched(write_offset + bytes_len, bytes_len);
                        }

                        if status == reqwest::StatusCode::OK
                            && session.total_bytes.load(Ordering::Acquire) == 0
                        {
                            session.total_bytes.store(bytes_len, Ordering::Release);
                        }

                        let total_now = session.total_bytes.load(Ordering::Acquire);
                        let should_promote = {
                            if let Ok(mut ranges) = session.ranges.lock() {
                                merge_range(&mut ranges, write_offset, write_offset + bytes_len);
                                is_fully_cached(&ranges, total_now)
                            } else {
                                false
                            }
                        };

                        if should_promote && !session.promoted.swap(true, Ordering::AcqRel) {
                            let cache_clone = Arc::clone(cache);
                            let cache_key = session.cache_key.clone();
                            let tmp_for_promote = session.tmp_path.clone();
                            tokio::task::spawn_blocking(move || {
                                if let Ok(mut guard) = cache_clone.lock() {
                                    let _ = guard.promote_from_file(&cache_key, &tmp_for_promote);
                                }
                            });
                        }

                        let covered = (write_offset + bytes_len).saturating_sub(start);
                        return Ok(covered);
                    }
                    Ok(Err(e)) => last_err = format!("upstream body error: {e}"),
                    Err(_) => last_err = "upstream body timeout".into(),
                }
            }
            Ok(Err(e)) => last_err = format!("upstream connect error: {e}"),
            Err(_) => last_err = "upstream connect timeout".into(),
        }
        tokio::time::sleep(Duration::from_millis(250 * (attempt as u64 + 1))).await;
    }

    Err(last_err)
}

/// Waits up to `wait` before issuing the next upstream fetch, aborting immediately if
/// `AVPlayer` closes the local TCP connection (e.g. user skipped or switched tracks).
async fn wait_for_pace_or_disconnect(socket: &mut TcpStream, wait: Duration) -> bool {
    if wait.is_zero() {
        return true;
    }
    let deadline = tokio::time::Instant::now() + wait;
    let mut probe = [0u8; 1];
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return true;
        }
        let remaining = deadline - now;
        tokio::select! {
            _ = tokio::time::sleep(remaining) => return true,
            ready = socket.readable() => {
                match ready {
                    Ok(()) => match socket.try_read(&mut probe) {
                        Ok(0) => return false,
                        Ok(_) => continue,
                        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                        Err(_) => return false,
                    },
                    Err(_) => return false,
                }
            }
        }
    }
}

async fn handle_proxy_connection(
    mut socket: TcpStream,
    sessions: Arc<Mutex<HashMap<String, Arc<ProxySession>>>>,
    cache: Arc<Mutex<MobileAudioStreamCache>>,
    http: reqwest::Client,
) -> io::Result<()> {
    let _ = socket.set_nodelay(true);

    // Read HTTP request header block (capped at 8 KiB).
    let mut req_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut chunk))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request read timeout"))??;
        if n == 0 {
            return Ok(());
        }
        req_buf.extend_from_slice(&chunk[..n]);
        if req_buf.windows(4).any(|w| w == b"\r\n\r\n") || req_buf.len() >= 8192 {
            break;
        }
    }

    let req_text = String::from_utf8_lossy(&req_buf);
    let mut lines = req_text.lines();
    let Some(first_line) = lines.next() else {
        return Ok(());
    };
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        socket
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    let path_only = raw_path.split('?').next().unwrap_or("");
    let token = path_only
        .strip_prefix("/stream/")
        .map(|s| s.strip_suffix(".m4a").unwrap_or(s))
        .unwrap_or("");

    let session = sessions
        .lock()
        .ok()
        .and_then(|map| map.get(token).cloned());
    let Some(session) = session else {
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    };

    let mut range_header: Option<(u64, Option<u64>)> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range_header = parse_http_range_header(val);
            }
        }
    }

    // Ensure we know exact `total_bytes` (fetches first 64 KiB if URL had no `clen` param).
    if session.total_bytes.load(Ordering::Acquire) == 0
        && fetch_upstream_range(&http, &session, &cache, 0, PROXY_INITIAL_CHUNK_BYTES)
            .await
            .is_err()
    {
        socket
            .write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
        return Ok(());
    }

    let total_bytes = session.total_bytes.load(Ordering::Acquire);
    if total_bytes == 0 {
        socket
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    let (is_partial, req_start, req_end) = match range_header {
        Some((start, end_opt)) => {
            if start >= total_bytes {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_bytes}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(resp.as_bytes()).await?;
                return Ok(());
            }
            let end = end_opt.unwrap_or(total_bytes - 1).min(total_bytes - 1);
            if end < start {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_bytes}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(resp.as_bytes()).await?;
                return Ok(());
            }
            (true, start, end)
        }
        None => (false, 0, total_bytes - 1),
    };

    let content_len = req_end - req_start + 1;
    let mime = session
        .mime_type
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "audio/mp4".to_string());

    let headers = if is_partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: {mime}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {req_start}-{req_end}/{total_bytes}\r\n\
             Content-Length: {content_len}\r\n\
             Connection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: {mime}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Length: {content_len}\r\n\
             Connection: close\r\n\r\n"
        )
    };
    socket.write_all(headers.as_bytes()).await?;

    if method == "HEAD" {
        socket.flush().await?;
        return Ok(());
    }

    let mut pos = req_start;
    while pos <= req_end {
        let cached_avail_end = session
            .ranges
            .lock()
            .ok()
            .and_then(|r| cached_end_at(&r, pos));

        let avail_end = match cached_avail_end {
            Some(e) => e,
            None => {
                let pace_wait = session
                    .pace_state
                    .lock()
                    .map(|mut ps| ps.delay_before_fetch(pos, session.pacing))
                    .unwrap_or(Duration::ZERO);
                if !wait_for_pace_or_disconnect(&mut socket, pace_wait).await {
                    return Ok(());
                }

                // Warm 64 KiB on initial byte-0 probe (`bytes=0-1`), quality-sized chunks on playback reads.
                let fetch_len = if pos == 0 && content_len <= PROXY_INITIAL_CHUNK_BYTES {
                    PROXY_INITIAL_CHUNK_BYTES
                } else {
                    session.pacing.chunk_bytes
                };
                match fetch_upstream_range(&http, &session, &cache, pos, fetch_len).await {
                    Ok(got) if got > 0 => pos + got,
                    _ => break,
                }
            }
        };

        let target_end = avail_end.min(req_end + 1);
        let mut cursor = pos;
        while cursor < target_end {
            let to_read = ((target_end - cursor) as usize).min(SOCKET_WRITE_SLICE_BYTES);
            let tmp_path = session.tmp_path.clone();
            let read_res =
                tokio::task::spawn_blocking(move || read_chunk_from_file(&tmp_path, cursor, to_read))
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
            let data = match read_res {
                Ok(d) if !d.is_empty() => d,
                _ => return Ok(()),
            };
            // If AVPlayer disconnects (skip/pause/seek), write_all errors and we stop upstream fetches immediately.
            if socket.write_all(&data).await.is_err() {
                return Ok(());
            }
            cursor += data.len() as u64;
        }
        pos = cursor;
    }

    let _ = socket.flush().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tempfile::TempDir;

    #[test]
    fn mobile_stream_cache_evicts_lru_and_evicts_all_qualities_for_track() {
        let dir = TempDir::new().unwrap();
        let mut cache = MobileAudioStreamCache::new(dir.path().join("audio"), 120);

        let f1 = dir.path().join("s1.tmp");
        let f2 = dir.path().join("s2.tmp");
        let f3 = dir.path().join("s3.tmp");
        std::fs::write(&f1, vec![1u8; 50]).unwrap();
        std::fs::write(&f2, vec![2u8; 50]).unwrap();
        std::fs::write(&f3, vec![3u8; 50]).unwrap();

        let k1 = stream_cache_key("ytm:a", AudioQuality::Low);
        let k2 = stream_cache_key("ytm:b", AudioQuality::Low);
        let k3 = stream_cache_key("ytm:c", AudioQuality::Low);

        cache.promote_from_file(&k1, &f1).unwrap();
        cache.promote_from_file(&k2, &f2).unwrap();
        // Touch ytm:a so ytm:b becomes least recently used.
        assert!(cache.get_path("ytm:a", AudioQuality::Low).is_some());
        cache.promote_from_file(&k3, &f3).unwrap();

        assert!(cache.get_path("ytm:a", AudioQuality::Low).is_some());
        assert!(cache.get_path("ytm:b", AudioQuality::Low).is_none());
        assert!(cache.get_path("ytm:c", AudioQuality::Low).is_some());
        assert_eq!(cache.stats().track_count, 2);
        assert_eq!(cache.stats().total_bytes, 100);

        cache.evict_track_uid("ytm:a");
        assert!(cache.get_path("ytm:a", AudioQuality::Low).is_none());
        assert_eq!(cache.stats().track_count, 1);
    }

    #[test]
    fn range_merging_and_http_range_parsing_work() {
        assert_eq!(parse_http_range_header("bytes=0-1"), Some((0, Some(1))));
        assert_eq!(parse_http_range_header("bytes=1024-"), Some((1024, None)));
        assert_eq!(parse_http_range_header("invalid"), None);

        let mut r = Vec::new();
        merge_range(&mut r, 0, 100);
        merge_range(&mut r, 200, 300);
        assert!(!is_fully_cached(&r, 300));
        merge_range(&mut r, 100, 200);
        assert_eq!(r, vec![(0, 300)]);
        assert!(is_fully_cached(&r, 300));
    }

    #[tokio::test]
    async fn local_stream_proxy_serves_ranges_dedups_and_promotes_completed_track() {
        let dir = TempDir::new().unwrap();
        let payload: Vec<u8> = (0..(PROXY_FETCH_CHUNK_LOW_BYTES as usize + 30_000))
            .map(|i| (i % 251) as u8)
            .collect();
        let total = payload.len();
        let payload_arc = Arc::new(payload.clone());
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&upstream_hits);

        // Mock upstream Range server mimicking googlevideo.com
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = upstream.accept().await {
                let data = Arc::clone(&payload_arc);
                let hits = Arc::clone(&hits_bg);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    hits.fetch_add(1, Ordering::Relaxed);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range = req
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case("range").then(|| parse_http_range_header(v))?
                        })
                        .unwrap_or((0, Some((data.len() - 1) as u64)));
                    let start = range.0 as usize;
                    let end = range.1.map(|e| e as usize).unwrap_or(data.len() - 1).min(data.len() - 1);
                    let slice = &data[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/mp4\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                });
            }
        });

        let cache = Arc::new(Mutex::new(MobileAudioStreamCache::new(
            dir.path().join("stream_audio"),
            10 * 1024 * 1024,
        )));
        let http = reqwest::Client::new();
        let proxy = LocalStreamProxy::start(
            &tokio::runtime::Handle::current(),
            http.clone(),
            Arc::clone(&cache),
            dir.path().join("stream_tmp"),
        )
        .unwrap();

        let remote_url = format!("http://{upstream_addr}/videoplayback?clen={total}");
        let proxy_url = proxy.register_stream("ytm:proxy_test", AudioQuality::Low, remote_url);

        // 1. AVPlayer-style 2-byte Range probe (`bytes=0-1`) fetches first 64 KiB once.
        let r1 = http
            .get(&proxy_url)
            .header("Range", "bytes=0-1")
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(r1.bytes().await.unwrap().as_ref(), &payload[0..2]);
        let hits_after_probe = upstream_hits.load(Ordering::Relaxed);
        assert_eq!(hits_after_probe, 1);

        // 2. Overlapping Range request (`bytes=0-1023`) is served 100% from local temp file (0 upstream hits!).
        let r2 = http
            .get(&proxy_url)
            .header("Range", "bytes=0-1023")
            .send()
            .await
            .unwrap();
        assert_eq!(r2.bytes().await.unwrap().as_ref(), &payload[0..1024]);
        assert_eq!(upstream_hits.load(Ordering::Relaxed), hits_after_probe);

        // 3. Full playback request finishes streaming and promotes file into persistent LRU cache!
        let r3 = http.get(&proxy_url).send().await.unwrap();
        assert_eq!(r3.status(), reqwest::StatusCode::OK);
        let full_body = r3.bytes().await.unwrap();
        assert_eq!(full_body.as_ref(), payload.as_slice());

        // Wait briefly for background spawn_blocking promotion to finish.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let cached_path = cache
            .lock()
            .unwrap()
            .get_path("ytm:proxy_test", AudioQuality::Low);
        assert!(cached_path.is_some());
        assert_eq!(std::fs::read(cached_path.unwrap()).unwrap(), payload);

        // 4. Registering the same (uid, quality) reuses the active session token.
        let reused_url = proxy.register_stream(
            "ytm:proxy_test",
            AudioQuality::Low,
            format!("http://{upstream_addr}/videoplayback?clen={total}"),
        );
        assert_eq!(reused_url, proxy_url);

        upstream_task.abort();
    }

    #[test]
    fn cross_quality_cache_reuse_avoids_cellular_redownload() {
        let dir = TempDir::new().unwrap();
        let mut cache = MobileAudioStreamCache::new(dir.path().join("audio"), 1024 * 1024);

        let src = dir.path().join("std.tmp");
        std::fs::write(&src, vec![7u8; 128]).unwrap();
        let std_key = stream_cache_key("ytm:song1", AudioQuality::Standard);
        cache.promote_from_file(&std_key, &src).unwrap();

        // Cellular Data Saver (`Low`) reuses cached `Standard` audio with 0 network bytes.
        assert!(cache
            .get_path_for_playback("ytm:song1", AudioQuality::Low)
            .is_some());
        assert!(cache
            .get_path_for_playback("ytm:song1", AudioQuality::Standard)
            .is_some());
        // `High` does not silently downgrade to `Standard`.
        assert!(cache
            .get_path_for_playback("ytm:song1", AudioQuality::High)
            .is_none());
    }

    #[test]
    fn pace_state_grants_initial_burst_paces_excess_and_resets_on_seek() {
        let profile = StreamPacingProfile::for_quality(AudioQuality::Low);
        let mut pace = PaceState::new();

        // Within initial burst: zero wait.
        assert_eq!(pace.delay_before_fetch(0, profile), Duration::ZERO);
        pace.record_fetched(profile.burst_bytes, profile.burst_bytes);

        // Exceeding burst immediately: non-zero wait.
        pace.record_fetched(profile.burst_bytes + 64 * 1024, 64 * 1024);
        assert!(pace.delay_before_fetch(profile.burst_bytes + 64 * 1024, profile) > Duration::ZERO);

        // Forward seek > 2 chunks ahead: resets burst for instant seek.
        let seek_pos = profile.burst_bytes + 64 * 1024 + profile.chunk_bytes * 3;
        assert_eq!(pace.delay_before_fetch(seek_pos, profile), Duration::ZERO);
    }
}
