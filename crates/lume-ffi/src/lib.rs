mod mp4_fix;
mod stream_cache;

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lume_core::{
    ArtistProfile, AudioQuality, CatalogSource, PlaybackSourceUsed, RemotePlaylistDetail,
    ResolvedStream, Track, TrackSource,
};
use lume_providers::{
    build_authorize_url, canonical_playlist_url, canonical_ytm_playlist_url, compact_artwork_url,
    exchange_authorization_code, fetch_spotify_album_embed, fetch_spotify_artist_embed,
    fetch_spotify_chart_tracks, fetch_spotify_track_oembed_cover, import_spotify_playlist_url,
    needs_spotify_album_artwork, parse_exportify_csv, refresh_spotify_token,
    resolve_spotify_to_ytm_video_id, ChainedLyricsProvider, LocalProvider, PkceChallenge,
    SpotifyWebClient, YouTubeMusicProvider, SPOTIFY_ACCOUNTS_TOKEN_URL,
    SPOTIFY_MOBILE_REDIRECT_URI, SPOTIFY_WEB_API_SCOPES,
};
use lume_storage::{ArtCache, Database, OfflineTrackRecord, SpotifyTokenSet, WEEKLY_CHARTS_TTL_S};
use serde::{Deserialize, Serialize};
use stream_cache::{
    LocalStreamProxy, MobileAudioStreamCache, DEFAULT_MOBILE_STREAM_CACHE_MAX_BYTES,
};
use tokio::runtime::Runtime;

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum LumeFfiError {
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    Storage { message: String },
    #[error("{message}")]
    Network { message: String },
    #[error("{message}")]
    Auth { message: String },
    #[error("{message}")]
    Internal { message: String },
}

impl LumeFfiError {
    fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: msg.into(),
        }
    }
    fn storage(msg: impl Into<String>) -> Self {
        Self::Storage {
            message: msg.into(),
        }
    }
    fn network(msg: impl Into<String>) -> Self {
        Self::Network {
            message: msg.into(),
        }
    }
    fn auth(msg: impl Into<String>) -> Self {
        Self::Auth {
            message: msg.into(),
        }
    }
    fn internal(msg: impl Into<String>) -> Self {
        Self::Internal {
            message: msg.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayableStreamDto {
    pub uri: String,
    pub is_offline: bool,
    pub source_used: PlaybackSourceUsed,
    pub resolved_video_id: Option<String>,
    #[serde(default)]
    pub artwork_uri: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfflineCoverBackfillDto {
    pub cached: usize,
    pub remaining: usize,
    pub total_offline: usize,
    pub network_failed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfflineEntryDto {
    pub track: Track,
    pub record: OfflineTrackRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileSpotifyAuthStartDto {
    pub authorize_url: String,
    pub code_verifier: String,
    pub state: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpotifySyncSummaryDto {
    pub display_name: String,
    pub liked_count: usize,
    pub playlist_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckDto {
    pub version: String,
    pub target_os: String,
    pub db_path: String,
    pub offline_dir: String,
    pub offline_track_count: usize,
    pub offline_storage_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicPaletteDto {
    pub bg_top: String,
    pub bg_mid: String,
    pub bg_bottom: String,
    pub accent: String,
    pub accent_soft: String,
}

#[derive(uniffi::Object)]
pub struct LumeMobileCore {
    runtime: Runtime,
    db: Mutex<Database>,
    ytm: YouTubeMusicProvider,
    lyrics: ChainedLyricsProvider,
    http: reqwest::Client,
    db_path: PathBuf,
    offline_dir: PathBuf,
    local_audio_dir: PathBuf,
    art_cache_dir: PathBuf,
    stream_cache: Arc<Mutex<MobileAudioStreamCache>>,
    stream_proxy: Option<LocalStreamProxy>,
    palette_cache: Mutex<HashMap<String, DynamicPaletteDto>>,
}

fn fnv1a_64_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in input.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn sanitize_filename(uid: &str) -> String {
    uid.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn to_file_uri(path: &Path) -> String {
    if let Ok(url) = reqwest::Url::from_file_path(path) {
        return url.to_string();
    }
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 16);
    for &b in raw.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'/'
            | b':' => encoded.push(b as char),
            other => {
                use std::fmt::Write as _;
                let _ = write!(&mut encoded, "%{other:02X}");
            }
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn parse_track_json(track_json: &str) -> Result<Track, LumeFfiError> {
    serde_json::from_str(track_json)
        .map_err(|e| LumeFfiError::invalid(format!("invalid Track JSON: {e}")))
}

fn to_json<T: Serialize>(value: &T) -> Result<String, LumeFfiError> {
    serde_json::to_string(value)
        .map_err(|e| LumeFfiError::internal(format!("JSON serialization failed: {e}")))
}

fn default_dynamic_palette() -> DynamicPaletteDto {
    DynamicPaletteDto {
        bg_top: "#181C2E".into(),
        bg_mid: "#0E111B".into(),
        bg_bottom: "#0A0C12".into(),
        accent: "#818CF8".into(),
        accent_soft: "rgba(99, 102, 241, 0.22)".into(),
    }
}

fn rgb_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn extract_palette_from_bytes(bytes: &[u8]) -> DynamicPaletteDto {
    if bytes.is_empty() {
        return default_dynamic_palette();
    }
    let Ok(img) = image::load_from_memory(bytes) else {
        return default_dynamic_palette();
    };
    let small = img.resize_exact(32, 32, image::imageops::FilterType::Triangle);
    let rgba = small.to_rgba8();

    let mut best_score = -1.0_f32;
    let mut best_rgb = (99_u8, 102_u8, 241_u8);
    let mut avg_r = 0.0_f64;
    let mut avg_g = 0.0_f64;
    let mut avg_b = 0.0_f64;
    let mut count = 0.0_f64;

    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        if a < 128 {
            continue;
        }
        let rf = r as f32 / 255.0;
        let gf = g as f32 / 255.0;
        let bf = b as f32 / 255.0;
        avg_r += rf as f64;
        avg_g += gf as f64;
        avg_b += bf as f64;
        count += 1.0;

        let max_c = rf.max(gf).max(bf);
        let min_c = rf.min(gf).min(bf);
        let sat = if max_c > 0.01 {
            (max_c - min_c) / max_c
        } else {
            0.0
        };
        let luma = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
        if luma > 0.10 && luma < 0.88 {
            let luma_bonus = 1.0 - (luma - 0.45).abs();
            let score = sat * 1.6 + luma_bonus * 0.4;
            if score > best_score {
                best_score = score;
                best_rgb = (r, g, b);
            }
        }
    }

    if count < 1.0 {
        return default_dynamic_palette();
    }

    let (dom_r, dom_g, dom_b) = if best_score >= 0.35 {
        best_rgb
    } else {
        (
            ((avg_r / count) * 255.0) as u8,
            ((avg_g / count) * 255.0) as u8,
            ((avg_b / count) * 255.0) as u8,
        )
    };

    // Rich dark glassmorphism tones (matching Lume Desktop's WCAG-safe vibrant tint).
    let scale_channel = |c: u8, factor: f32, floor: u8, ceil: u8| -> u8 {
        ((c as f32 * factor).round() as u8).clamp(floor, ceil)
    };

    let top = rgb_hex(
        scale_channel(dom_r, 0.46, 18, 128),
        scale_channel(dom_g, 0.46, 16, 120),
        scale_channel(dom_b, 0.46, 20, 132),
    );
    let mid = rgb_hex(
        scale_channel(dom_r, 0.24, 12, 74),
        scale_channel(dom_g, 0.24, 12, 70),
        scale_channel(dom_b, 0.24, 16, 82),
    );
    let bottom = rgb_hex(
        scale_channel(dom_r, 0.11, 8, 34),
        scale_channel(dom_g, 0.11, 8, 32),
        scale_channel(dom_b, 0.11, 12, 38),
    );

    // Bright readable accent normalized for dark backgrounds.
    let ar = dom_r as f32 / 255.0;
    let ag = dom_g as f32 / 255.0;
    let ab = dom_b as f32 / 255.0;
    let luma = (0.2126 * ar + 0.7152 * ag + 0.0722 * ab).max(0.01);
    let target_luma = luma.clamp(0.55, 0.78);
    let boost = (target_luma / luma).min(2.2);
    let acc_r = ((ar * boost * 255.0).round() as u8).clamp(90, 255);
    let acc_g = ((ag * boost * 255.0).round() as u8).clamp(90, 255);
    let acc_b = ((ab * boost * 255.0).round() as u8).clamp(90, 255);

    DynamicPaletteDto {
        bg_top: top,
        bg_mid: mid,
        bg_bottom: bottom,
        accent: rgb_hex(acc_r, acc_g, acc_b),
        accent_soft: format!("rgba({acc_r}, {acc_g}, {acc_b}, 0.22)"),
    }
}

fn extract_ytm_playlist_id(input: &str) -> String {
    let trimmed = input.trim();
    if let Some(pos) = trimmed.find("list=") {
        let rest = &trimmed[pos + 5..];
        rest.split('&').next().unwrap_or(trimmed).trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn strip_file_scheme(uri_or_path: &str) -> PathBuf {
    let trimmed = uri_or_path.trim();
    if let Some(stripped) = trimmed.strip_prefix("file://") {
        if let Ok(parsed) = reqwest::Url::parse(trimmed) {
            if let Ok(path) = parsed.to_file_path() {
                return path;
            }
            return PathBuf::from(percent_decode_path(parsed.path()));
        }
        PathBuf::from(percent_decode_path(stripped))
    } else {
        PathBuf::from(trimmed)
    }
}

const OFFLINE_RANGE_CHUNK_BYTES: u64 = 512 * 1024;
const VISIONOS_STREAM_UA: &str =
    "com.google.ios.youtube/0.1 (RealityDevice14,1; U; CPU OS 17_0 like Mac OS X; en_US)";

fn parse_content_range_total(header_val: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let text = header_val?.to_str().ok()?;
    let total_str = text.rsplit('/').next()?;
    total_str.trim().parse::<u64>().ok()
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

struct DownloadedChunk {
    bytes: Vec<u8>,
    status: u16,
    total_bytes: Option<u64>,
    content_type: Option<String>,
}

/// Downloads an audio stream to `tmp_path` using 512 KiB HTTP `Range` chunks with per-chunk retry.
///
/// YouTube `googlevideo.com` throttles plain un-ranged `GET` requests (~35 KiB/s) and frequently
/// resets long-lived connections mid-body; chunked `Range: bytes=start-end` streams at full CDN
/// speed (5–10 MiB/s) with constant low RAM usage on iOS.
async fn download_url_chunked_to_file(
    http: &reqwest::Client,
    url: &str,
    tmp_path: &Path,
) -> Result<(u64, String), LumeFfiError> {
    let mut file = std::fs::File::create(tmp_path)
        .map_err(|e| LumeFfiError::storage(format!("unable to create offline temp file: {e}")))?;

    let mut offset: u64 = 0;
    let mut total_bytes: Option<u64> = parse_url_clen(url);
    let mut mime_type = "audio/mp4".to_string();

    loop {
        if let Some(total) = total_bytes {
            if offset >= total {
                break;
            }
        }

        let end = match total_bytes {
            Some(total) => (offset + OFFLINE_RANGE_CHUNK_BYTES - 1).min(total - 1),
            None => offset + OFFLINE_RANGE_CHUNK_BYTES - 1,
        };
        let range_header = format!("bytes={offset}-{end}");

        let mut last_err = String::new();
        let mut chunk_ok: Option<DownloadedChunk> = None;

        for attempt in 0..3_u32 {
            let req = http
                .get(url)
                .header(reqwest::header::USER_AGENT, VISIONOS_STREAM_UA)
                .header(reqwest::header::RANGE, &range_header);

            match tokio::time::timeout(Duration::from_secs(20), req.send()).await {
                Ok(Ok(resp)) => {
                    let status = resp.status().as_u16();
                    if status == 416 {
                        chunk_ok = Some(DownloadedChunk {
                            bytes: Vec::new(),
                            status: 416,
                            total_bytes,
                            content_type: None,
                        });
                        break;
                    }
                    if status == 403 || status == 429 {
                        last_err = format!("YouTube CDN returned HTTP {status} (rate limit / expired URL)");
                        tokio::time::sleep(Duration::from_millis(600 * (attempt as u64 + 1))).await;
                        continue;
                    }
                    if !(200..300).contains(&status) {
                        last_err = format!("Audio server returned HTTP {status}");
                        tokio::time::sleep(Duration::from_millis(400 * (attempt as u64 + 1))).await;
                        continue;
                    }

                    let parsed_total = parse_content_range_total(
                        resp.headers().get(reqwest::header::CONTENT_RANGE),
                    )
                    .or_else(|| if status == 200 { resp.content_length() } else { None });
                    let ct = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.split(';').next())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());

                    match tokio::time::timeout(Duration::from_secs(20), resp.bytes()).await {
                        Ok(Ok(bytes)) => {
                            chunk_ok = Some(DownloadedChunk {
                                bytes: bytes.to_vec(),
                                status,
                                total_bytes: parsed_total,
                                content_type: ct,
                            });
                            break;
                        }
                        Ok(Err(_)) => {
                            last_err = "Connection interrupted while downloading audio chunk".into();
                        }
                        Err(_) => {
                            last_err = "Audio chunk download timed out".into();
                        }
                    }
                }
                Ok(Err(_)) => {
                    last_err = "Network error contacting audio server".into();
                }
                Err(_) => {
                    last_err = "Connection timed out contacting audio server".into();
                }
            }

            tokio::time::sleep(Duration::from_millis(400 * (attempt as u64 + 1))).await;
        }

        let Some(DownloadedChunk {
            bytes,
            status,
            total_bytes: resp_total,
            content_type: ct,
        }) = chunk_ok
        else {
            let _ = std::fs::remove_file(tmp_path);
            return Err(LumeFfiError::network(last_err));
        };

        if let Some(m) = ct {
            mime_type = m;
        }
        if let Some(t) = resp_total {
            total_bytes = Some(t);
        }

        if status == 416 || bytes.is_empty() {
            break;
        }

        let mut bytes = bytes;
        if offset == 0 {
            mp4_fix::patch_fmp4_moov_durations_in_place(&mut bytes);
        }

        file.write_all(&bytes)
            .map_err(|e| LumeFfiError::storage(format!("writing offline audio failed: {e}")))?;
        offset = offset.saturating_add(bytes.len() as u64);

        // If the server ignored Range and returned the full body in HTTP 200, we're done.
        if status == 200 {
            break;
        }
        if total_bytes.is_none() && (bytes.len() as u64) < OFFLINE_RANGE_CHUNK_BYTES {
            break;
        }
    }

    file.flush()
        .map_err(|e| LumeFfiError::storage(format!("flushing offline audio failed: {e}")))?;
    drop(file);

    if offset == 0 {
        let _ = std::fs::remove_file(tmp_path);
        return Err(LumeFfiError::network("Downloaded audio stream was empty"));
    }

    Ok((offset, mime_type))
}

impl LumeMobileCore {
    async fn resolve_remote_http_stream(
        &self,
        track: &Track,
        force_rematch: bool,
    ) -> Result<(String, PlaybackSourceUsed, Option<String>), LumeFfiError> {
        match &track.source {
            TrackSource::YouTubeMusic { video_id } => {
                let resolved = self
                    .ytm
                    .resolve_stream_for_video_id(video_id)
                    .await
                    .map_err(|e| LumeFfiError::network(e.to_string()))?;
                match resolved {
                    ResolvedStream::HttpUrl { url, source } => {
                        Ok((url, source, Some(video_id.clone())))
                    }
                    _ => Err(LumeFfiError::network(
                        "Direct HTTP audio stream unavailable for this YouTube track",
                    )),
                }
            }
            TrackSource::Spotify { .. } => {
                let matched =
                    resolve_spotify_to_ytm_video_id(track, &self.db, &self.ytm, force_rematch)
                        .await
                        .map_err(|e| LumeFfiError::network(e.to_string()))?;
                let resolved = self
                    .ytm
                    .resolve_stream_for_video_id(&matched.yt_video_id)
                    .await
                    .map_err(|e| LumeFfiError::network(e.to_string()))?;
                match resolved {
                    ResolvedStream::HttpUrl { url, .. } => Ok((
                        url,
                        PlaybackSourceUsed::YouTubeFallback,
                        Some(matched.yt_video_id),
                    )),
                    _ => Err(LumeFfiError::network(
                        "Direct HTTP audio stream unavailable for matched Spotify track",
                    )),
                }
            }
            TrackSource::Local { path } => {
                let resolved_path = self.resolve_existing_local_audio(path);
                Ok((
                    to_file_uri(&resolved_path),
                    PlaybackSourceUsed::LocalFile,
                    None,
                ))
            }
        }
    }

    fn offline_audio_path(&self, track_uid: &str) -> PathBuf {
        self.offline_dir
            .join(format!("{}.m4a", sanitize_filename(track_uid)))
    }

    fn offline_cover_path(&self, track_uid: &str) -> PathBuf {
        self.offline_dir
            .join("covers")
            .join(format!("{}.jpg", sanitize_filename(track_uid)))
    }

    /// Resolves an offline audio file on disk even after iOS rotates the app's sandbox
    /// container UUID across `.ipa` updates/reinstalls. Returns `(current_path, was_relocated)`.
    fn resolve_existing_offline_file(
        &self,
        track_uid: &str,
        stored_path: &str,
    ) -> Option<(PathBuf, bool)> {
        let direct = PathBuf::from(stored_path);
        if is_non_empty_file(&direct) {
            return Some((direct, false));
        }
        if let Some(name) = direct.file_name() {
            let relocated = self.offline_dir.join(name);
            if is_non_empty_file(&relocated) {
                return Some((relocated, true));
            }
        }
        let canonical = self.offline_audio_path(track_uid);
        if is_non_empty_file(&canonical) {
            return Some((canonical, true));
        }
        None
    }

    /// Resolves an imported local audio file even after iOS container UUID rotation.
    fn resolve_existing_local_audio(&self, stored_path: &Path) -> PathBuf {
        if is_non_empty_file(stored_path) {
            return stored_path.to_path_buf();
        }
        if let Some(name) = stored_path.file_name() {
            let relocated = self.local_audio_dir.join(name);
            if is_non_empty_file(&relocated) {
                return relocated;
            }
        }
        stored_path.to_path_buf()
    }

    fn heal_relocated_offline_paths(db: &Database, offline_dir: &Path) {
        let Ok(entries) = db.list_offline_tracks() else {
            return;
        };
        for (track, rec) in entries {
            let direct = PathBuf::from(&rec.file_path);
            if is_non_empty_file(&direct) {
                continue;
            }
            let by_name = direct
                .file_name()
                .map(|n| offline_dir.join(n))
                .filter(|p| is_non_empty_file(p));
            let by_uid = offline_dir.join(format!("{}.m4a", sanitize_filename(&track.uid)));
            let healed = by_name.or_else(|| is_non_empty_file(&by_uid).then_some(by_uid));
            if let Some(path) = healed {
                let _ = db.update_offline_track_path(&track.uid, &path.to_string_lossy());
            }
        }
    }

    fn local_artwork_uri_for_track(&self, track: &Track) -> Option<String> {
        let offline_cover = self.offline_cover_path(&track.uid);
        if is_non_empty_file(&offline_cover) {
            return Some(to_file_uri(&offline_cover));
        }
        let art_ref = track.artwork_ref.as_deref()?.trim();
        if art_ref.is_empty()
            || art_ref.starts_with("http://")
            || art_ref.starts_with("https://")
            || art_ref.starts_with("file://")
        {
            return None;
        }
        let local_jpg = self
            .art_cache_dir
            .join(format!("local_{}.jpg", sanitize_filename(art_ref)));
        if is_non_empty_file(&local_jpg) {
            return Some(to_file_uri(&local_jpg));
        }
        let art_cache = ArtCache::new(self.art_cache_dir.clone(), 64 * 1024 * 1024, 32);
        if let Some(src_art) = art_cache.art_path(art_ref) {
            if std::fs::copy(&src_art, &local_jpg).is_ok() && is_non_empty_file(&local_jpg) {
                return Some(to_file_uri(&local_jpg));
            }
        }
        None
    }

    fn resolve_track_local_art(&self, track: &mut Track) {
        if let Some(local_uri) = self.local_artwork_uri_for_track(track) {
            track.artwork_ref = Some(local_uri);
        }
    }

    fn resolve_tracks_local_art(&self, tracks: &mut [Track]) {
        for t in tracks.iter_mut() {
            self.resolve_track_local_art(t);
        }
    }
}

#[uniffi::export]
impl LumeMobileCore {
    /// Initializes the shared Rust core using explicit iOS/mobile app-container paths.
    #[uniffi::constructor]
    pub fn new(data_dir: String, cache_dir: String) -> Result<Arc<Self>, LumeFfiError> {
        let data_path = PathBuf::from(data_dir.trim());
        let cache_path = PathBuf::from(cache_dir.trim());
        if data_path.as_os_str().is_empty() || cache_path.as_os_str().is_empty() {
            return Err(LumeFfiError::invalid(
                "data_dir and cache_dir must be non-empty paths",
            ));
        }

        let offline_dir = data_path.join("offline");
        std::fs::create_dir_all(&offline_dir)
            .map_err(|e| LumeFfiError::storage(format!("failed to create offline dir: {e}")))?;

        let local_audio_dir = data_path.join("local_audio");
        std::fs::create_dir_all(&local_audio_dir)
            .map_err(|e| LumeFfiError::storage(format!("failed to create local_audio dir: {e}")))?;

        let art_cache_dir = cache_path.join("art");
        std::fs::create_dir_all(&art_cache_dir)
            .map_err(|e| LumeFfiError::storage(format!("failed to create art cache dir: {e}")))?;

        let ytm_cache = cache_path.join("ytm");
        std::fs::create_dir_all(&ytm_cache)
            .map_err(|e| LumeFfiError::storage(format!("failed to create ytm cache dir: {e}")))?;

        let db_path = data_path.join("lume.db");
        let db = Database::open(&db_path).map_err(|e| LumeFfiError::storage(e.to_string()))?;
        Self::heal_relocated_offline_paths(&db, &offline_dir);

        let ytm = YouTubeMusicProvider::new(ytm_cache, None)
            .map_err(|e| LumeFfiError::internal(e.to_string()))?;
        let lyrics = ChainedLyricsProvider::new("https://lrclib.net".to_string());

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| LumeFfiError::internal(format!("failed to build HTTP client: {e}")))?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lume-ffi-tokio")
            .enable_all()
            .build()
            .map_err(|e| LumeFfiError::internal(format!("failed to build tokio runtime: {e}")))?;

        let stream_cache = Arc::new(Mutex::new(MobileAudioStreamCache::new(
            cache_path.join("stream_audio"),
            DEFAULT_MOBILE_STREAM_CACHE_MAX_BYTES,
        )));
        let stream_proxy = LocalStreamProxy::start(
            runtime.handle(),
            http.clone(),
            Arc::clone(&stream_cache),
            cache_path.join("stream_tmp"),
        )
        .ok();

        Ok(Arc::new(Self {
            runtime,
            db: Mutex::new(db),
            ytm,
            lyrics,
            http,
            db_path,
            offline_dir,
            local_audio_dir,
            art_cache_dir,
            stream_cache,
            stream_proxy,
            palette_cache: Mutex::new(HashMap::new()),
        }))
    }

    pub fn health_check_json(&self) -> Result<String, LumeFfiError> {
        let (offline_track_count, offline_storage_bytes) = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            let count = db
                .list_offline_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
                .len();
            let bytes = db
                .offline_storage_total_bytes()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?;
            (count, bytes)
        };
        to_json(&HealthCheckDto {
            version: env!("CARGO_PKG_VERSION").to_string(),
            target_os: std::env::consts::OS.to_string(),
            db_path: self.db_path.to_string_lossy().into_owned(),
            offline_dir: self.offline_dir.to_string_lossy().into_owned(),
            offline_track_count,
            offline_storage_bytes,
        })
    }

    /// Resolves a track to an AVPlayer-ready URI, prioritizing locally cached offline audio first.
    pub fn resolve_playable_track_json(
        &self,
        track_json: String,
        force_rematch: bool,
    ) -> Result<String, LumeFfiError> {
        let track = parse_track_json(&track_json)?;
        let local_art = self.local_artwork_uri_for_track(&track);

        if !force_rematch {
            let offline_hit = {
                let db = self
                    .db
                    .lock()
                    .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                db.get_offline_track(&track.uid)
                    .map_err(|e| LumeFfiError::storage(e.to_string()))?
            };
            if let Some(rec) = offline_hit {
                if let Some((path, relocated)) =
                    self.resolve_existing_offline_file(&track.uid, &rec.file_path)
                {
                    if relocated {
                        if let Ok(db) = self.db.lock() {
                            let _ = db.update_offline_track_path(
                                &track.uid,
                                &path.to_string_lossy(),
                            );
                        }
                    }
                    let _ = mp4_fix::patch_fmp4_file_in_place(&path);
                    return to_json(&PlayableStreamDto {
                        uri: to_file_uri(&path),
                        is_offline: true,
                        source_used: PlaybackSourceUsed::LocalFile,
                        resolved_video_id: None,
                        artwork_uri: local_art,
                    });
                }
            } else {
                // Safety net: if the offline .m4a exists in the current container even without
                // a matching DB path, still play it cleanly offline.
                let canonical = self.offline_audio_path(&track.uid);
                if is_non_empty_file(&canonical) {
                    let _ = mp4_fix::patch_fmp4_file_in_place(&canonical);
                    return to_json(&PlayableStreamDto {
                        uri: to_file_uri(&canonical),
                        is_offline: true,
                        source_used: PlaybackSourceUsed::LocalFile,
                        resolved_video_id: None,
                        artwork_uri: local_art,
                    });
                }
            }
        }

        if let TrackSource::Local { path } = &track.source {
            let resolved_path = self.resolve_existing_local_audio(path);
            return to_json(&PlayableStreamDto {
                uri: to_file_uri(&resolved_path),
                is_offline: true,
                source_used: PlaybackSourceUsed::LocalFile,
                resolved_video_id: None,
                artwork_uri: local_art,
            });
        }

        let active_quality = self.ytm.audio_quality();
        if !force_rematch {
            let cached_hit = self
                .stream_cache
                .lock()
                .ok()
                .and_then(|mut c| c.get_path_for_playback(&track.uid, active_quality));
            if let Some(cached_path) = cached_hit {
                let _ = mp4_fix::patch_fmp4_file_in_place(&cached_path);
                let source_used = match &track.source {
                    TrackSource::Spotify { .. } => PlaybackSourceUsed::YouTubeFallback,
                    TrackSource::YouTubeMusic { .. } => PlaybackSourceUsed::YouTubeDirect,
                    TrackSource::Local { .. } => PlaybackSourceUsed::LocalFile,
                };
                return to_json(&PlayableStreamDto {
                    uri: to_file_uri(&cached_path),
                    is_offline: false,
                    source_used,
                    resolved_video_id: None,
                    artwork_uri: local_art,
                });
            }
        } else if let Some(proxy) = &self.stream_proxy {
            proxy.invalidate_track(&track.uid);
        } else if let Ok(mut cache) = self.stream_cache.lock() {
            cache.evict_track_uid(&track.uid);
        }

        let (url, source_used, resolved_video_id) = self
            .runtime
            .block_on(self.resolve_remote_http_stream(&track, force_rematch))?;

        let playable_uri = if (url.starts_with("http://") || url.starts_with("https://"))
            && self.stream_proxy.is_some()
        {
            self.stream_proxy
                .as_ref()
                .map(|proxy| proxy.register_stream(&track.uid, active_quality, url.clone()))
                .unwrap_or(url)
        } else {
            url
        };

        to_json(&PlayableStreamDto {
            uri: playable_uri,
            is_offline: false,
            source_used,
            resolved_video_id,
            artwork_uri: local_art,
        })
    }

    /// Downloads a track's M4A/audio stream to local offline storage, caches its album artwork
    /// on disk (so Airplane Mode still displays cover art), and caches lyrics for driving mode.
    pub fn download_track_offline_json(&self, track_json: String) -> Result<String, LumeFfiError> {
        let mut track = parse_track_json(&track_json)?;
        if needs_spotify_album_artwork(&track) {
            if let TrackSource::Spotify { id } = &track.source {
                if let Some(cover) = self
                    .runtime
                    .block_on(fetch_spotify_track_oembed_cover(&self.http, id))
                {
                    track.artwork_ref = Some(cover.clone());
                    if let Ok(db) = self.db.lock() {
                        let _ = db.update_track_artwork(&track.uid, &cover);
                    }
                }
            }
        }

        // Best-effort cover art download to disk for 100% Airplane-Mode offline rendering.
        if let Some(art_url) = track.artwork_ref.clone() {
            if art_url.starts_with("http://") || art_url.starts_with("https://") {
                let cover_path = self.offline_cover_path(&track.uid);
                if !is_non_empty_file(&cover_path) {
                    if let Some(parent) = cover_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let cover_tmp = cover_path.with_extension("jpg.tmp");
                    let http = self.http.clone();
                    self.runtime.block_on(async move {
                        if let Ok(resp) = http.get(&art_url).send().await {
                            if resp.status().is_success() {
                                if let Ok(bytes) = resp.bytes().await {
                                    if !bytes.is_empty()
                                        && bytes.len() <= 5 * 1024 * 1024
                                        && std::fs::write(&cover_tmp, &bytes).is_ok()
                                    {
                                        let _ = std::fs::rename(&cover_tmp, &cover_path);
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
        let (url, _, _) = self
            .runtime
            .block_on(self.resolve_remote_http_stream(&track, false))?;

        if url.starts_with("file://") {
            return Err(LumeFfiError::invalid(
                "track is already a local file on device",
            ));
        }

        let target_path = self
            .offline_dir
            .join(format!("{}.m4a", sanitize_filename(&track.uid)));
        let tmp_path = target_path.with_extension("m4a.tmp");

        let (bytes_written, mime_type) = self.runtime.block_on(async {
            let res = download_url_chunked_to_file(&self.http, &url, &tmp_path).await;
            match res {
                Ok(ok) => {
                    std::fs::rename(&tmp_path, &target_path).map_err(|e| {
                        LumeFfiError::storage(format!("finalizing offline file failed: {e}"))
                    })?;
                    Ok(ok)
                }
                Err(err) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    Err(err)
                }
            }
        })?;

        let record = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.upsert_offline_track(
                &track,
                &target_path.to_string_lossy(),
                bytes_written,
                &mime_type,
            )
            .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };

        // Best-effort lyrics pre-cache so synced lyrics also work completely offline.
        let _ = self.fetch_lyrics_json(track_json, false);

        self.resolve_track_local_art(&mut track);
        to_json(&OfflineEntryDto { track, record })
    }

    pub fn list_offline_tracks_json(&self) -> Result<String, LumeFfiError> {
        let mut items: Vec<OfflineEntryDto> = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_offline_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
                .into_iter()
                .map(|(track, record)| OfflineEntryDto { track, record })
                .collect()
        };
        for item in &mut items {
            self.resolve_track_local_art(&mut item.track);
        }
        to_json(&items)
    }

    pub fn delete_offline_track(&self, track_uid: String) -> Result<(), LumeFfiError> {
        let uid = track_uid.trim();
        let removed_path = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.delete_offline_track(uid)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        if let Some(path) = removed_path {
            let p = PathBuf::from(&path);
            if p.exists() {
                let _ = std::fs::remove_file(&p);
            }
            if let Some(name) = p.file_name() {
                let relocated = self.offline_dir.join(name);
                if relocated.exists() {
                    let _ = std::fs::remove_file(relocated);
                }
            }
        }
        let canonical = self.offline_audio_path(uid);
        if canonical.exists() {
            let _ = std::fs::remove_file(canonical);
        }
        let cover = self.offline_cover_path(uid);
        if cover.exists() {
            let _ = std::fs::remove_file(cover);
        }
        Ok(())
    }

    pub fn offline_storage_bytes(&self) -> Result<u64, LumeFfiError> {
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.offline_storage_total_bytes()
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn list_playlist_offline_counts_json(&self) -> Result<String, LumeFfiError> {
        let counts = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_playlist_offline_counts()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        to_json(&counts)
    }

    pub fn search_ytm_json(&self, query: String, limit: u32) -> Result<String, LumeFfiError> {
        let cap = (limit as usize).clamp(1, 50);
        let result = self
            .runtime
            .block_on(self.ytm.search_catalog_full(&query, cap, (cap / 2).max(4), 8, 8))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&result)
    }

    pub fn get_charts_json(
        &self,
        indonesia: bool,
        limit: u32,
        force_refresh: bool,
    ) -> Result<String, LumeFfiError> {
        let chart_key = if indonesia {
            "ytm:mobile:id"
        } else {
            "ytm:mobile:global"
        };

        if !force_refresh {
            let cached = {
                let db = self
                    .db
                    .lock()
                    .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                db.get_cached_chart(chart_key, WEEKLY_CHARTS_TTL_S)
                    .map_err(|e| LumeFfiError::storage(e.to_string()))?
            };
            if let Some(mut c) = cached {
                if c.is_fresh && !c.tracks.is_empty() {
                    self.resolve_tracks_local_art(&mut c.tracks);
                    return to_json(&c.tracks);
                }
            }
        }

        let cap = (limit as usize).clamp(1, 50);
        match self.runtime.block_on(self.ytm.fetch_charts(indonesia, cap)) {
            Ok(mut tracks) => {
                if !tracks.is_empty() {
                    let db = self
                        .db
                        .lock()
                        .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                    let _ = db.put_cached_chart(chart_key, &tracks);
                }
                self.resolve_tracks_local_art(&mut tracks);
                to_json(&tracks)
            }
            Err(err) => {
                // Offline fallback: return stale cached charts if available.
                let stale = {
                    let db = self
                        .db
                        .lock()
                        .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                    db.get_cached_chart(chart_key, WEEKLY_CHARTS_TTL_S)
                        .map_err(|e| LumeFfiError::storage(e.to_string()))?
                };
                if let Some(mut c) = stale {
                    if !c.tracks.is_empty() {
                        self.resolve_tracks_local_art(&mut c.tracks);
                        return to_json(&c.tracks);
                    }
                }
                Err(LumeFfiError::network(err.to_string()))
            }
        }
    }

    pub fn get_artist_profile_json(&self, artist_id: String) -> Result<String, LumeFfiError> {
        let profile = self
            .runtime
            .block_on(self.ytm.get_artist_profile(&artist_id))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&profile)
    }

    pub fn get_album_detail_json(&self, album_id: String) -> Result<String, LumeFfiError> {
        let album = self
            .runtime
            .block_on(self.ytm.get_album_detail(&album_id))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&album)
    }

    pub fn get_ytm_playlist_detail_json(
        &self,
        playlist_id: String,
    ) -> Result<String, LumeFfiError> {
        let detail = self
            .runtime
            .block_on(self.ytm.get_playlist_detail(&playlist_id))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&detail)
    }

    pub fn list_playlists_json(&self) -> Result<String, LumeFfiError> {
        let playlists = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_playlists()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        to_json(&playlists)
    }

    pub fn create_playlist_json(&self, name: String) -> Result<String, LumeFfiError> {
        let playlist = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.create_playlist(&name)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        to_json(&playlist)
    }

    pub fn delete_playlist(&self, playlist_id: String) -> Result<(), LumeFfiError> {
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.delete_playlist(&playlist_id)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn get_playlist_tracks_json(&self, playlist_id: String) -> Result<String, LumeFfiError> {
        let mut tracks = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.get_playlist_tracks(&playlist_id)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        self.resolve_tracks_local_art(&mut tracks);
        to_json(&tracks)
    }

    pub fn add_track_to_playlist(
        &self,
        playlist_id: String,
        track_json: String,
    ) -> Result<(), LumeFfiError> {
        let track = parse_track_json(&track_json)?;
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.upsert_track(&track, None)
            .map_err(|e| LumeFfiError::storage(e.to_string()))?;
        db.add_track_to_playlist(&playlist_id, &track.uid)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn remove_track_from_playlist(
        &self,
        playlist_id: String,
        position: u32,
    ) -> Result<(), LumeFfiError> {
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.remove_track_from_playlist(&playlist_id, position as usize)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn reorder_playlist_track(
        &self,
        playlist_id: String,
        from_pos: u32,
        to_pos: u32,
    ) -> Result<(), LumeFfiError> {
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.reorder_playlist_track(&playlist_id, from_pos as usize, to_pos as usize)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn set_track_liked(&self, track_json: String, liked: bool) -> Result<(), LumeFfiError> {
        let track = parse_track_json(&track_json)?;
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.upsert_track(&track, None)
            .map_err(|e| LumeFfiError::storage(e.to_string()))?;
        db.set_local_favorite(&track.uid, liked)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn list_liked_tracks_json(&self) -> Result<String, LumeFfiError> {
        let mut tracks = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_unified_liked_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        self.resolve_tracks_local_art(&mut tracks);
        to_json(&tracks)
    }

    pub fn record_play_history(&self, track_json: String) -> Result<(), LumeFfiError> {
        let track = parse_track_json(&track_json)?;
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.record_play_history(&track)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn list_recent_tracks_json(&self, limit: u32) -> Result<String, LumeFfiError> {
        let cap = (limit as usize).clamp(1, 100);
        let mut tracks = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_recent_tracks(cap)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        self.resolve_tracks_local_art(&mut tracks);
        to_json(&tracks)
    }

    pub fn fetch_lyrics_json(
        &self,
        track_json: String,
        force_refresh: bool,
    ) -> Result<String, LumeFfiError> {
        let track = parse_track_json(&track_json)?;
        let db = Database::open(&self.db_path).map_err(|e| LumeFfiError::storage(e.to_string()))?;
        let data = self
            .runtime
            .block_on(self.lyrics.fetch(&track, &db, force_refresh))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&data)
    }

    /// Generates an OAuth 2.0 PKCE challenge and authorize URL using `lumemusic://callback`.
    pub fn begin_spotify_mobile_auth_json(&self, client_id: String) -> Result<String, LumeFfiError> {
        let cid = client_id.trim();
        if cid.is_empty() {
            return Err(LumeFfiError::invalid("Spotify Client ID cannot be empty"));
        }
        let pkce = PkceChallenge::generate();
        let authorize_url = build_authorize_url(
            cid,
            SPOTIFY_MOBILE_REDIRECT_URI,
            SPOTIFY_WEB_API_SCOPES,
            &pkce,
        )
        .map_err(|e| LumeFfiError::auth(e.to_string()))?;

        to_json(&MobileSpotifyAuthStartDto {
            authorize_url,
            code_verifier: pkce.code_verifier,
            state: pkce.state,
            redirect_uri: SPOTIFY_MOBILE_REDIRECT_URI.to_string(),
        })
    }

    /// Exchanges a mobile OAuth callback code for a `SpotifyTokenSet` JSON (store in iOS Keychain!).
    pub fn exchange_spotify_mobile_code_json(
        &self,
        client_id: String,
        code: String,
        code_verifier: String,
    ) -> Result<String, LumeFfiError> {
        let token_set = self
            .runtime
            .block_on(exchange_authorization_code(
                SPOTIFY_ACCOUNTS_TOKEN_URL,
                client_id.trim(),
                code.trim(),
                SPOTIFY_MOBILE_REDIRECT_URI,
                code_verifier.trim(),
            ))
            .map_err(|e| LumeFfiError::auth(e.to_string()))?;
        to_json(&token_set)
    }

    pub fn refresh_spotify_token_json(
        &self,
        client_id: String,
        token_json: String,
    ) -> Result<String, LumeFfiError> {
        let current: SpotifyTokenSet = serde_json::from_str(&token_json)
            .map_err(|e| LumeFfiError::invalid(format!("invalid SpotifyTokenSet JSON: {e}")))?;
        let refreshed = self
            .runtime
            .block_on(refresh_spotify_token(client_id.trim(), &current))
            .map_err(|e| LumeFfiError::auth(e.to_string()))?;
        to_json(&refreshed)
    }

    pub fn sync_spotify_library_json(&self, access_token: String) -> Result<String, LumeFfiError> {
        let token = access_token.trim();
        if token.is_empty() {
            return Err(LumeFfiError::auth("Spotify access token is empty"));
        }
        let client = SpotifyWebClient::new();
        let (profile, liked_tracks, playlists_with_tracks) = self.runtime.block_on(async {
            let profile = client
                .get_profile(token)
                .await
                .map_err(|e| LumeFfiError::auth(e.to_string()))?;
            let liked = client
                .get_liked_tracks(token)
                .await
                .map_err(|e| LumeFfiError::network(e.to_string()))?;
            let playlists = client
                .get_playlists(token)
                .await
                .map_err(|e| LumeFfiError::network(e.to_string()))?;

            let mut full_playlists = Vec::with_capacity(playlists.len());
            for pl in playlists {
                if let Ok(tracks) = client.get_playlist_tracks(token, &pl.id).await {
                    full_playlists.push((pl, tracks));
                }
            }
            Ok::<_, LumeFfiError>((profile, liked, full_playlists))
        })?;

        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.sync_spotify_liked_tracks(&liked_tracks)
            .map_err(|e| LumeFfiError::storage(e.to_string()))?;

        let mut synced_ids = std::collections::HashSet::with_capacity(playlists_with_tracks.len());
        for (pl, tracks) in &playlists_with_tracks {
            db.upsert_synced_spotify_playlist(&pl.id, &pl.name, tracks)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?;
            synced_ids.insert(pl.id.clone());
        }
        let _ = db.prune_stale_synced_spotify_playlists(&synced_ids);

        to_json(&SpotifySyncSummaryDto {
            display_name: profile.display_name,
            liked_count: liked_tracks.len(),
            playlist_count: playlists_with_tracks.len(),
        })
    }

    pub fn import_spotify_playlist_url_json(&self, url: String) -> Result<String, LumeFfiError> {
        let imported = self
            .runtime
            .block_on(import_spotify_playlist_url(url.trim()))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        let playlist = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.upsert_imported_spotify_playlist(
                &imported.name,
                &imported.source_url,
                &imported.tracks,
            )
            .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        to_json(&playlist)
    }

    pub fn rematch_spotify_track(
        &self,
        spotify_track_id: String,
        yt_video_id: String,
    ) -> Result<(), LumeFfiError> {
        let sp_id = spotify_track_id.trim();
        let uid = TrackSource::Spotify {
            id: sp_id.to_string(),
        }
        .canonical_uid();
        if let Some(proxy) = &self.stream_proxy {
            proxy.invalidate_track(&uid);
        } else if let Ok(mut cache) = self.stream_cache.lock() {
            cache.evict_track_uid(&uid);
        }
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.put_yt_mapping(sp_id, yt_video_id.trim(), 1.0)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn rename_playlist(&self, playlist_id: String, new_name: String) -> Result<(), LumeFfiError> {
        let db = self
            .db
            .lock()
            .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
        db.rename_playlist(&playlist_id, &new_name)
            .map_err(|e| LumeFfiError::storage(e.to_string()))
    }

    pub fn import_ytm_playlist_url_json(&self, url_or_id: String) -> Result<String, LumeFfiError> {
        let playlist_id = extract_ytm_playlist_id(&url_or_id);
        if playlist_id.is_empty() {
            return Err(LumeFfiError::invalid("YouTube Music playlist URL/ID is empty"));
        }
        let detail = self
            .runtime
            .block_on(self.ytm.get_playlist_detail(&playlist_id))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        let source_url = canonical_ytm_playlist_url(&detail.id);
        let (playlist, _) = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.upsert_imported_ytm_playlist(&detail.name, &source_url, &detail.tracks)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        to_json(&playlist)
    }

    pub fn import_exportify_csv_json(
        &self,
        csv_text: String,
        playlist_name: String,
    ) -> Result<String, LumeFfiError> {
        let name = if playlist_name.trim().is_empty() {
            "Imported CSV Playlist"
        } else {
            playlist_name.trim()
        };
        // Preserve full Unicode name bytes (including emoji names like "💪💪", "🤗🤗", "😭😭")
        // so distinct non-ASCII playlists never collide onto the same SQLite `source_url` key.
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in name.as_bytes() {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let source_tag = format!("csv:{hash:016x}:{name}");
        let imported = parse_exportify_csv(&csv_text, name, &source_tag)
            .map_err(|e| LumeFfiError::invalid(e.to_string()))?;
        let playlist = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.upsert_imported_spotify_playlist(
                &imported.name,
                &imported.source_url,
                &imported.tracks,
            )
            .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        to_json(&playlist)
    }

    /// Copies a user-picked local audio file into the iOS app container and indexes it via `lofty`.
    pub fn import_local_audio_file_json(
        &self,
        source_uri_or_path: String,
        file_name: String,
    ) -> Result<String, LumeFfiError> {
        let src = strip_file_scheme(&source_uri_or_path);
        if !src.is_file() {
            return Err(LumeFfiError::invalid("selected local audio file not found"));
        }

        let safe_name = file_name
            .trim()
            .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
        let final_name = if safe_name.is_empty() {
            src.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("imported_audio.m4a")
                .to_string()
        } else {
            safe_name
        };

        let dest = self.local_audio_dir.join(&final_name);
        if src != dest {
            std::fs::copy(&src, &dest)
                .map_err(|e| LumeFfiError::storage(format!("failed to copy audio file: {e}")))?;
        }

        let mut tracks = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            let mut art_cache = ArtCache::new(self.art_cache_dir.clone(), 64 * 1024 * 1024, 128);
            let local = LocalProvider::new(self.db_path.clone());
            local
                .scan_folders(std::slice::from_ref(&self.local_audio_dir), &db, &mut art_cache)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?;
            db.list_local_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        self.resolve_tracks_local_art(&mut tracks);
        to_json(&tracks)
    }

    pub fn list_local_tracks_json(&self) -> Result<String, LumeFfiError> {
        let mut tracks = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_local_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        self.resolve_tracks_local_art(&mut tracks);
        to_json(&tracks)
    }

    pub fn search_local_tracks_json(&self, query: String) -> Result<String, LumeFfiError> {
        let mut tracks = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.search_local_tracks(&query, 50)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };
        self.resolve_tracks_local_art(&mut tracks);
        to_json(&tracks)
    }

    pub fn clear_all_offline_tracks(&self) -> Result<(), LumeFfiError> {
        let entries = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            let list = db
                .list_offline_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?;
            for (track, _) in &list {
                let _ = db.delete_offline_track(&track.uid);
            }
            list
        };
        for (track, rec) in entries {
            let p = PathBuf::from(&rec.file_path);
            if p.exists() {
                let _ = std::fs::remove_file(&p);
            }
            if let Some(name) = p.file_name() {
                let relocated = self.offline_dir.join(name);
                if relocated.exists() {
                    let _ = std::fs::remove_file(relocated);
                }
            }
            let canonical = self.offline_audio_path(&track.uid);
            if canonical.exists() {
                let _ = std::fs::remove_file(canonical);
            }
            let cover = self.offline_cover_path(&track.uid);
            if cover.exists() {
                let _ = std::fs::remove_file(cover);
            }
        }
        Ok(())
    }

    /// Backfills missing on-disk album covers (`offline/covers/<uid>.jpg`) for tracks that
    /// were downloaded offline before on-disk cover caching was added — without re-downloading
    /// any audio `.m4a` files. Pass `max_batch = 0` for an instant zero-network status count.
    pub fn backfill_offline_covers_json(&self, max_batch: u32) -> Result<String, LumeFfiError> {
        let entries = {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.list_offline_tracks()
                .map_err(|e| LumeFfiError::storage(e.to_string()))?
        };

        let total_offline = entries.len();
        let mut missing: Vec<Track> = Vec::new();
        for (track, _) in entries {
            if !is_non_empty_file(&self.offline_cover_path(&track.uid)) {
                missing.push(track);
            }
        }

        if max_batch == 0 || missing.is_empty() {
            return to_json(&OfflineCoverBackfillDto {
                cached: 0,
                remaining: missing.len(),
                total_offline,
                network_failed: false,
            });
        }

        let cap = (max_batch as usize).clamp(1, 60);
        let batch: Vec<(Track, PathBuf)> = missing
            .iter()
            .take(cap)
            .map(|t| (t.clone(), self.offline_cover_path(&t.uid)))
            .collect();

        let covers_dir = self.offline_dir.join("covers");
        let _ = std::fs::create_dir_all(&covers_dir);

        const COVER_CONCURRENCY: usize = 6;
        let http = self.http.clone();
        let (cached, enriched_urls, network_failed) = self.runtime.block_on(async move {
            let mut cached_count: usize = 0;
            let mut enriched: Vec<(String, String)> = Vec::new();
            let mut net_fail = false;

            for chunk in batch.chunks(COVER_CONCURRENCY) {
                let mut set = tokio::task::JoinSet::new();
                for (track, cover_path) in chunk {
                    let client = http.clone();
                    let track = track.clone();
                    let cover_path = cover_path.clone();
                    set.spawn(async move {
                        let mut enriched_url: Option<String> = None;
                        let mut art_url = track.artwork_ref.clone().unwrap_or_default();

                        if needs_spotify_album_artwork(&track) {
                            if let TrackSource::Spotify { id } = &track.source {
                                if let Some(cover) =
                                    fetch_spotify_track_oembed_cover(&client, id).await
                                {
                                    enriched_url = Some(cover.clone());
                                    art_url = cover;
                                }
                            }
                        }

                        if !art_url.starts_with("http://") && !art_url.starts_with("https://") {
                            return (false, enriched_url.map(|u| (track.uid, u)), false);
                        }

                        match tokio::time::timeout(
                            Duration::from_secs(12),
                            client.get(&art_url).send(),
                        )
                        .await
                        {
                            Ok(Ok(resp)) if resp.status().is_success() => {
                                if let Ok(Ok(bytes)) =
                                    tokio::time::timeout(Duration::from_secs(12), resp.bytes())
                                        .await
                                {
                                    if !bytes.is_empty() && bytes.len() <= 5 * 1024 * 1024 {
                                        let tmp = cover_path.with_extension("jpg.tmp");
                                        if std::fs::write(&tmp, &bytes).is_ok()
                                            && std::fs::rename(&tmp, &cover_path).is_ok()
                                        {
                                            return (
                                                true,
                                                enriched_url.map(|u| (track.uid, u)),
                                                false,
                                            );
                                        }
                                    }
                                }
                                (false, enriched_url.map(|u| (track.uid, u)), false)
                            }
                            Ok(Ok(_)) => (false, enriched_url.map(|u| (track.uid, u)), false),
                            Ok(Err(_)) | Err(_) => {
                                (false, enriched_url.map(|u| (track.uid, u)), true)
                            }
                        }
                    });
                }

                let mut chunk_ok = 0usize;
                let mut chunk_net_err = 0usize;
                while let Some(joined) = set.join_next().await {
                    if let Ok((saved, maybe_url, was_net_err)) = joined {
                        if saved {
                            cached_count += 1;
                            chunk_ok += 1;
                        }
                        if let Some(pair) = maybe_url {
                            enriched.push(pair);
                        }
                        if was_net_err {
                            chunk_net_err += 1;
                        }
                    }
                }

                // Abort early when offline / in Airplane Mode instead of waiting on every chunk.
                if chunk_ok == 0 && chunk_net_err > 0 {
                    net_fail = true;
                    break;
                }
            }

            (cached_count, enriched, net_fail)
        });

        if !enriched_urls.is_empty() {
            if let Ok(db) = self.db.lock() {
                let _ = db.update_tracks_artwork_batch(&enriched_urls);
            }
        }

        let remaining = missing
            .iter()
            .filter(|t| !is_non_empty_file(&self.offline_cover_path(&t.uid)))
            .count();

        to_json(&OfflineCoverBackfillDto {
            cached,
            remaining,
            total_offline,
            network_failed,
        })
    }

    pub fn search_spotify_catalog_json(
        &self,
        access_token: String,
        query: String,
        limit: u32,
    ) -> Result<String, LumeFfiError> {
        let token = access_token.trim();
        if token.is_empty() {
            return Err(LumeFfiError::auth("Spotify access token is empty"));
        }
        let cap = (limit as usize).clamp(1, 30);
        let client = SpotifyWebClient::new();
        let catalog = self
            .runtime
            .block_on(client.search_catalog(token, &query, cap))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&catalog)
    }

    /// Updates the preferred YouTube Music audio streaming quality (`low`, `standard`, `high`).
    pub fn set_audio_quality(&self, quality: String) -> Result<(), LumeFfiError> {
        self.ytm.set_audio_quality(AudioQuality::from_str_lossy(&quality));
        Ok(())
    }

    /// Returns current on-disk streaming audio LRU cache usage (`track_count`, `total_bytes`, `max_bytes`).
    pub fn stream_cache_stats_json(&self) -> Result<String, LumeFfiError> {
        let stats = self
            .stream_cache
            .lock()
            .map_err(|_| LumeFfiError::internal("stream cache mutex poisoned"))?
            .stats();
        to_json(&stats)
    }

    /// Clears only the temporary LRU streamed audio cache (never touches permanent offline downloads).
    pub fn clear_stream_cache(&self) -> Result<(), LumeFfiError> {
        self.stream_cache
            .lock()
            .map_err(|_| LumeFfiError::internal("stream cache mutex poisoned"))?
            .clear();
        Ok(())
    }

    /// Extracts WCAG-safe dynamic album-art glassmorphism colors (matching Lume Desktop),
    /// backed by an in-memory + on-disk JSON palette cache and compact 64-96px cover fetches so
    /// replaying tracks never re-downloads HD cover art just for palette extraction.
    pub fn extract_palette_json(&self, artwork_ref: String) -> Result<String, LumeFfiError> {
        let trimmed = artwork_ref.trim();
        if trimmed.is_empty() {
            return to_json(&default_dynamic_palette());
        }

        if let Ok(guard) = self.palette_cache.lock() {
            if let Some(hit) = guard.get(trimmed) {
                return to_json(hit);
            }
        }

        let palette_dir = self.art_cache_dir.join("palettes");
        let palette_file = palette_dir.join(format!("{}.json", fnv1a_64_hex(trimmed)));
        if let Ok(raw) = std::fs::read_to_string(&palette_file) {
            if let Ok(cached) = serde_json::from_str::<DynamicPaletteDto>(&raw) {
                if let Ok(mut guard) = self.palette_cache.lock() {
                    if guard.len() >= 256 {
                        guard.clear();
                    }
                    guard.insert(trimmed.to_string(), cached.clone());
                }
                return to_json(&cached);
            }
        }

        let bytes = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            let fetch_url = compact_artwork_url(trimmed, 96);
            self.runtime.block_on(async {
                match self.http.get(&fetch_url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default()
                    }
                    _ => Vec::new(),
                }
            })
        } else {
            let path = strip_file_scheme(trimmed);
            std::fs::read(path).unwrap_or_default()
        };

        let extracted = extract_palette_from_bytes(&bytes);
        if !bytes.is_empty() {
            if let Ok(mut guard) = self.palette_cache.lock() {
                if guard.len() >= 256 {
                    guard.clear();
                }
                guard.insert(trimmed.to_string(), extracted.clone());
            }
            if std::fs::create_dir_all(&palette_dir).is_ok() {
                if let Ok(serialized) = serde_json::to_string(&extracted) {
                    let _ = std::fs::write(&palette_file, serialized);
                }
            }
        }

        to_json(&extracted)
    }

    /// Fetches genuine 640×640 HD Spotify album artwork via Spotify's unauthenticated oEmbed
    /// endpoint for imported tracks missing real album covers, persists resolved URLs to SQLite,
    /// and returns a JSON map of `{ track_uid: artwork_url }`.
    pub fn enrich_spotify_artwork_json(
        &self,
        tracks_json: String,
        max_batch: u32,
    ) -> Result<String, LumeFfiError> {
        let tracks: Vec<Track> = serde_json::from_str(&tracks_json)
            .map_err(|e| LumeFfiError::invalid(format!("invalid tracks JSON: {e}")))?;
        let cap = (max_batch as usize).clamp(1, 48);

        let mut seen = HashSet::new();
        let mut batch: Vec<(String, String)> = Vec::new();
        for t in tracks {
            if !needs_spotify_album_artwork(&t) {
                continue;
            }
            if let TrackSource::Spotify { id } = &t.source {
                if seen.insert(t.uid.clone()) {
                    batch.push((t.uid.clone(), id.clone()));
                    if batch.len() >= cap {
                        break;
                    }
                }
            }
        }

        if batch.is_empty() {
            let empty: HashMap<String, String> = HashMap::new();
            return to_json(&empty);
        }

        const OEMBED_CONCURRENCY: usize = 6;
        let http = self.http.clone();
        let resolved: Vec<(String, String)> = self.runtime.block_on(async move {
            let mut out = Vec::with_capacity(batch.len());
            for chunk in batch.chunks(OEMBED_CONCURRENCY) {
                let mut set = tokio::task::JoinSet::new();
                for (uid, sp_id) in chunk {
                    let client = http.clone();
                    let uid = uid.clone();
                    let sp_id = sp_id.clone();
                    set.spawn(async move {
                        fetch_spotify_track_oembed_cover(&client, &sp_id)
                            .await
                            .map(|url| (uid, url))
                    });
                }
                while let Some(joined) = set.join_next().await {
                    if let Ok(Some(pair)) = joined {
                        out.push(pair);
                    }
                }
            }
            out
        });

        if !resolved.is_empty() {
            let db = self
                .db
                .lock()
                .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
            db.update_tracks_artwork_batch(&resolved)
                .map_err(|e| LumeFfiError::storage(e.to_string()))?;
        }

        let map: HashMap<String, String> = resolved.into_iter().collect();
        to_json(&map)
    }

    /// Fetches Spotify Top 50 Indonesia or Global chart tracks (public embed, no login needed)
    /// with weekly SQLite caching + offline fallback (matching Lume Desktop).
    pub fn get_spotify_charts_json(
        &self,
        indonesia: bool,
        limit: u32,
        force_refresh: bool,
    ) -> Result<String, LumeFfiError> {
        let chart_key = if indonesia {
            "sp:mobile:id"
        } else {
            "sp:mobile:global"
        };

        if !force_refresh {
            let cached = {
                let db = self
                    .db
                    .lock()
                    .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                db.get_cached_chart(chart_key, WEEKLY_CHARTS_TTL_S)
                    .map_err(|e| LumeFfiError::storage(e.to_string()))?
            };
            if let Some(mut c) = cached {
                if c.is_fresh && !c.tracks.is_empty() {
                    self.resolve_tracks_local_art(&mut c.tracks);
                    return to_json(&c.tracks);
                }
            }
        }

        let cap = (limit as usize).clamp(1, 50);
        match self.runtime.block_on(fetch_spotify_chart_tracks(indonesia, cap)) {
            Ok(mut tracks) => {
                if !tracks.is_empty() {
                    let db = self
                        .db
                        .lock()
                        .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                    let _ = db.put_cached_chart(chart_key, &tracks);
                }
                self.resolve_tracks_local_art(&mut tracks);
                to_json(&tracks)
            }
            Err(err) => {
                let stale = {
                    let db = self
                        .db
                        .lock()
                        .map_err(|_| LumeFfiError::internal("database mutex poisoned"))?;
                    db.get_cached_chart(chart_key, WEEKLY_CHARTS_TTL_S)
                        .map_err(|e| LumeFfiError::storage(e.to_string()))?
                };
                if let Some(mut c) = stale {
                    if !c.tracks.is_empty() {
                        self.resolve_tracks_local_art(&mut c.tracks);
                        return to_json(&c.tracks);
                    }
                }
                Err(LumeFfiError::network(err.to_string()))
            }
        }
    }

    pub fn get_spotify_artist_profile_json(&self, artist_id: String) -> Result<String, LumeFfiError> {
        let embed = self
            .runtime
            .block_on(fetch_spotify_artist_embed(&artist_id))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        let profile = ArtistProfile {
            id: embed.artist_id,
            source: CatalogSource::Spotify,
            name: embed.name,
            avatar_url: embed.avatar_url,
            description: None,
            subscriber_label: Some("Spotify Artist".to_string()),
            top_tracks: embed.top_tracks,
            albums: Vec::new(),
            singles: Vec::new(),
            playlists: Vec::new(),
        };
        to_json(&profile)
    }

    pub fn get_spotify_album_detail_json(&self, album_id: String) -> Result<String, LumeFfiError> {
        let album = self
            .runtime
            .block_on(fetch_spotify_album_embed(&album_id))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&album)
    }

    pub fn get_spotify_remote_playlist_detail_json(
        &self,
        playlist_id_or_url: String,
    ) -> Result<String, LumeFfiError> {
        let trimmed = playlist_id_or_url.trim();
        let url = if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("spotify:")
        {
            trimmed.to_string()
        } else {
            canonical_playlist_url(trimmed)
        };
        let imported = self
            .runtime
            .block_on(import_spotify_playlist_url(&url))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        let is_truncated = imported.tracks.len() >= 100;
        let detail = RemotePlaylistDetail {
            id: imported.spotify_id,
            source: CatalogSource::Spotify,
            name: imported.name,
            owner: Some("Spotify".to_string()),
            cover_url: imported.cover_url,
            source_url: imported.source_url,
            tracks: imported.tracks,
            is_truncated_embed: is_truncated,
        };
        to_json(&detail)
    }

    /// Resolves an artist name (e.g. from any Track row or Player) to a browsable YTM `ArtistSummary`.
    pub fn resolve_artist_by_name_json(&self, artist_name: String) -> Result<String, LumeFfiError> {
        let trimmed = artist_name.trim();
        if trimmed.is_empty() {
            return Ok("null".to_string());
        }
        let catalog = self
            .runtime
            .block_on(self.ytm.search_catalog_full(trimmed, 1, 6, 1, 1))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        let needle = trimmed.to_ascii_lowercase();
        let best = catalog
            .artists
            .iter()
            .find(|a| a.name.to_ascii_lowercase() == needle)
            .or_else(|| catalog.artists.first())
            .cloned();
        to_json(&best)
    }

    /// Generates Smart Shuffle recommendations using YouTube Music AutoMix/Radio seeded from
    /// up to 3 tracks across any source (YouTube Music, Spotify via `yt_mappings`, or Local).
    pub fn get_smart_shuffle_recommendations_json(
        &self,
        seed_tracks_json: String,
        exclude_tracks_json: String,
        limit: u32,
    ) -> Result<String, LumeFfiError> {
        let seeds: Vec<Track> = serde_json::from_str(&seed_tracks_json)
            .map_err(|e| LumeFfiError::invalid(format!("invalid seed tracks JSON: {e}")))?;
        let excludes: Vec<Track> = serde_json::from_str(&exclude_tracks_json)
            .map_err(|e| LumeFfiError::invalid(format!("invalid exclude tracks JSON: {e}")))?;
        let cap = (limit as usize).clamp(1, 30);

        let tracks = self
            .runtime
            .block_on(lume_providers::generate_smart_shuffle_recommendations(
                &self.ytm,
                Some(&self.db),
                &seeds,
                &excludes,
                cap,
            ))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&tracks)
    }

    /// Generates a fresh 256-bit zero-knowledge E2EE Sync Code embedding `relay_url`.
    pub fn generate_sync_code(&self, relay_url: String) -> Result<String, LumeFfiError> {
        lume_providers::generate_sync_code(&relay_url)
            .map_err(|e| LumeFfiError::invalid(e.to_string()))
    }

    /// Validates a `lume-sync-v1:...` Sync Code and returns non-secret summary JSON.
    pub fn parse_sync_code_json(&self, sync_code: String) -> Result<String, LumeFfiError> {
        let creds = lume_providers::parse_sync_code(&sync_code)
            .map_err(|e| LumeFfiError::invalid(e.to_string()))?;
        to_json(&creds.summary())
    }

    /// Runs a full bidirectional E2EE cloud playlist sync (`GET -> decrypt -> merge -> encrypt -> PUT`)
    /// using an independent WAL SQLite handle so UI/playback queries are never blocked during network I/O.
    pub fn sync_playlists_cloud_json(&self, sync_code: String) -> Result<String, LumeFfiError> {
        self.sync_playlists_cloud_with_mode_json(sync_code, "merge".to_string())
    }

    /// Runs an E2EE cloud playlist sync with explicit reconciliation mode:
    /// - `"merge"` (default bidirectional sync with Smart Auto-Dedup)
    /// - `"pull_replace"` (replace local playlists from cloud 1:1, keeping offline audio intact)
    /// - `"force_push"` (overwrite cloud vault from this device's playlists)
    pub fn sync_playlists_cloud_with_mode_json(
        &self,
        sync_code: String,
        mode: String,
    ) -> Result<String, LumeFfiError> {
        let creds = lume_providers::parse_sync_code(&sync_code)
            .map_err(|e| LumeFfiError::invalid(e.to_string()))?;
        let parsed_mode = lume_providers::CloudSyncMode::parse_str(&mode)
            .map_err(|e| LumeFfiError::invalid(e.to_string()))?;
        let client = lume_providers::CloudSyncClient::new();
        let report = self
            .runtime
            .block_on(client.sync_with_mode_path(&self.db_path, &creds, parsed_mode))
            .map_err(|e| LumeFfiError::network(e.to_string()))?;
        to_json(&report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_ytm_track(video_id: &str) -> Track {
        let source = TrackSource::YouTubeMusic {
            video_id: video_id.to_string(),
        };
        Track {
            uid: source.canonical_uid(),
            source,
            title: "Night Drive".into(),
            artists: vec!["Lume Artist".into()],
            album: Some("Highway EP".into()),
            duration_ms: 215_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    #[test]
    fn mobile_core_initializes_and_reports_health() {
        let dir = TempDir::new().unwrap();
        let core = LumeMobileCore::new(
            dir.path().join("data").to_string_lossy().into_owned(),
            dir.path().join("cache").to_string_lossy().into_owned(),
        )
        .unwrap();

        let health: HealthCheckDto =
            serde_json::from_str(&core.health_check_json().unwrap()).unwrap();
        assert_eq!(health.offline_track_count, 0);
        assert_eq!(health.offline_storage_bytes, 0);
        assert!(Path::new(&health.db_path).exists());
    }

    #[test]
    fn playlist_like_and_history_round_trip_over_json_boundary() {
        let dir = TempDir::new().unwrap();
        let core = LumeMobileCore::new(
            dir.path().join("data").to_string_lossy().into_owned(),
            dir.path().join("cache").to_string_lossy().into_owned(),
        )
        .unwrap();

        let created: lume_core::Playlist =
            serde_json::from_str(&core.create_playlist_json("Driving Mix".into()).unwrap())
                .unwrap();
        assert_eq!(created.name, "Driving Mix");

        let track = sample_ytm_track("drv001");
        let track_json = serde_json::to_string(&track).unwrap();
        core.add_track_to_playlist(created.id.clone(), track_json.clone())
            .unwrap();
        core.set_track_liked(track_json.clone(), true).unwrap();
        core.record_play_history(track_json).unwrap();

        let pl_tracks: Vec<Track> =
            serde_json::from_str(&core.get_playlist_tracks_json(created.id).unwrap()).unwrap();
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(pl_tracks[0].title, "Night Drive");

        let liked: Vec<Track> =
            serde_json::from_str(&core.list_liked_tracks_json().unwrap()).unwrap();
        assert_eq!(liked.len(), 1);

        let recent: Vec<Track> =
            serde_json::from_str(&core.list_recent_tracks_json(10).unwrap()).unwrap();
        assert_eq!(recent.len(), 1);
    }

    #[test]
    fn offline_file_takes_priority_without_network_and_deletes_cleanly() {
        let dir = TempDir::new().unwrap();
        let core = LumeMobileCore::new(
            dir.path().join("data").to_string_lossy().into_owned(),
            dir.path().join("cache").to_string_lossy().into_owned(),
        )
        .unwrap();

        let track = sample_ytm_track("offline_vid_99");
        let audio_file = core.offline_dir.join("ytm_offline_vid_99.m4a");
        std::fs::write(&audio_file, b"fake-m4a-bytes").unwrap();

        {
            let db = core.db.lock().unwrap();
            db.upsert_offline_track(
                &track,
                &audio_file.to_string_lossy(),
                14,
                "audio/mp4",
            )
            .unwrap();
        }

        let resolved: PlayableStreamDto = serde_json::from_str(
            &core
                .resolve_playable_track_json(serde_json::to_string(&track).unwrap(), false)
                .unwrap(),
        )
        .unwrap();
        assert!(resolved.is_offline);
        assert!(resolved.uri.starts_with("file://"));
        assert_eq!(resolved.source_used, PlaybackSourceUsed::LocalFile);
        assert_eq!(core.offline_storage_bytes().unwrap(), 14);

        core.delete_offline_track(track.uid.clone()).unwrap();
        assert!(!audio_file.exists());
        assert_eq!(core.offline_storage_bytes().unwrap(), 0);
    }

    #[test]
    fn spotify_mobile_auth_uses_custom_url_scheme_and_pkce() {
        let dir = TempDir::new().unwrap();
        let core = LumeMobileCore::new(
            dir.path().join("data").to_string_lossy().into_owned(),
            dir.path().join("cache").to_string_lossy().into_owned(),
        )
        .unwrap();

        let started: MobileSpotifyAuthStartDto = serde_json::from_str(
            &core
                .begin_spotify_mobile_auth_json("test_client_id".into())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(started.redirect_uri, "lumemusic://callback");
        assert!(started.authorize_url.contains("lumemusic%3A%2F%2Fcallback"));
        assert!(started.authorize_url.contains("code_challenge_method=S256"));
        assert!(!started.code_verifier.is_empty());
        assert!(!started.state.is_empty());
    }

    #[test]
    fn rename_csv_import_clear_offline_and_palette_work() {
        let dir = TempDir::new().unwrap();
        let core = LumeMobileCore::new(
            dir.path().join("data").to_string_lossy().into_owned(),
            dir.path().join("cache").to_string_lossy().into_owned(),
        )
        .unwrap();

        let pl: lume_core::Playlist =
            serde_json::from_str(&core.create_playlist_json("Old Name".into()).unwrap()).unwrap();
        core.rename_playlist(pl.id.clone(), "Road Trip".into())
            .unwrap();
        let list: Vec<lume_core::Playlist> =
            serde_json::from_str(&core.list_playlists_json().unwrap()).unwrap();
        assert_eq!(list[0].name, "Road Trip");

        let csv = "Track URI,Track Name,Artist Name(s),Album Name,Duration (ms)\n\
                   spotify:track:abc123,Pelangi,HIVI!,Kereta Kencan,220000\n";
        let imported: lume_core::Playlist = serde_json::from_str(
            &core
                .import_exportify_csv_json(csv.into(), "Exportify Mix".into())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(imported.name, "Exportify Mix");
        assert_eq!(imported.track_count, 1);

        // Emoji-only CSV playlist names must remain distinct and never overwrite each other.
        for emoji_name in ["💪💪", "🤗🤗", "😭😭"] {
            let p: lume_core::Playlist = serde_json::from_str(
                &core
                    .import_exportify_csv_json(csv.into(), emoji_name.into())
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(p.name, emoji_name);
        }
        let all_pls: Vec<lume_core::Playlist> =
            serde_json::from_str(&core.list_playlists_json().unwrap()).unwrap();
        assert_eq!(all_pls.len(), 5);

        // Verify palette extraction on a synthetic crimson PNG image.
        let mut img = image::RgbaImage::new(8, 8);
        for p in img.pixels_mut() {
            *p = image::Rgba([200, 32, 36, 255]);
        }
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut png_bytes, image::ImageFormat::Png)
            .unwrap();
        let pal = extract_palette_from_bytes(png_bytes.get_ref());
        assert!(pal.bg_top.starts_with('#'));
        assert!(pal.accent.starts_with('#'));

        // Verify artwork enrichment skips tracks that already have official Spotify album covers.
        let already_artworked = Track {
            uid: "spotify:track:4cOdK2wGLETKBW3PvgPWqT".into(),
            source: TrackSource::Spotify {
                id: "4cOdK2wGLETKBW3PvgPWqT".into(),
            },
            title: "Already Covered".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration_ms: 180_000,
            artwork_ref: Some("https://i.scdn.co/image/ab67616d0000b273abcdef0123456789".into()),
            is_liked: false,
        };
        let enriched_json = core
            .enrich_spotify_artwork_json(
                serde_json::to_string(&vec![already_artworked]).unwrap(),
                12,
            )
            .unwrap();
        let enriched_map: HashMap<String, String> = serde_json::from_str(&enriched_json).unwrap();
        assert!(enriched_map.is_empty());

        // Verify playlist track reordering persists in SQLite.
        let t1 = sample_ytm_track("reorder0001");
        let t2 = sample_ytm_track("reorder0002");
        core.add_track_to_playlist(pl.id.clone(), serde_json::to_string(&t1).unwrap())
            .unwrap();
        core.add_track_to_playlist(pl.id.clone(), serde_json::to_string(&t2).unwrap())
            .unwrap();
        core.reorder_playlist_track(pl.id.clone(), 1, 0).unwrap();
        let ordered: Vec<Track> =
            serde_json::from_str(&core.get_playlist_tracks_json(pl.id.clone()).unwrap()).unwrap();
        assert_eq!(ordered[0].uid, t2.uid);
        assert_eq!(ordered[1].uid, t1.uid);

        // Verify playlist offline counts & on-disk offline cover URI resolution.
        {
            let db = core.db.lock().unwrap();
            let fake_audio = dir.path().join("t2.m4a");
            std::fs::write(&fake_audio, b"m4a-data").unwrap();
            db.upsert_offline_track(&t2, &fake_audio.to_string_lossy(), 8, "audio/mp4")
                .unwrap();
        }
        let cover_path = core.offline_cover_path(&t2.uid);
        std::fs::create_dir_all(cover_path.parent().unwrap()).unwrap();
        std::fs::write(&cover_path, b"jpg-bytes").unwrap();

        let counts: HashMap<String, usize> =
            serde_json::from_str(&core.list_playlist_offline_counts_json().unwrap()).unwrap();
        assert_eq!(counts.get(&pl.id).copied(), Some(1));

        let with_art: Vec<Track> =
            serde_json::from_str(&core.get_playlist_tracks_json(pl.id.clone()).unwrap()).unwrap();
        assert!(with_art[0]
            .artwork_ref
            .as_deref()
            .unwrap_or_default()
            .starts_with("file://"));
    }

    #[test]
    fn chunked_range_downloader_reassembles_multi_chunk_http_206_payload() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let payload: Vec<u8> = (0..(OFFLINE_RANGE_CHUNK_BYTES as usize + 12_345))
                .map(|i| (i % 251) as u8)
                .collect();
            let total = payload.len();
            let payload_arc = Arc::new(payload.clone());

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut start = 0usize;
                    let mut end = total - 1;
                    for line in req.lines() {
                        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                            let mut parts = rest.trim().split('-');
                            if let Some(s) = parts.next().and_then(|v| v.parse::<usize>().ok()) {
                                start = s;
                            }
                            if let Some(e) = parts.next().and_then(|v| v.parse::<usize>().ok()) {
                                end = e.min(total - 1);
                            }
                        }
                    }
                    let slice = &payload_arc[start..=end];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/mp4\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    sock.write_all(header.as_bytes()).await.unwrap();
                    sock.write_all(slice).await.unwrap();
                }
            });

            let dir = TempDir::new().unwrap();
            let out_path = dir.path().join("chunked.m4a.tmp");
            let client = reqwest::Client::new();
            let url = format!("http://{addr}/videoplayback?clen={total}");

            let (written, mime) = download_url_chunked_to_file(&client, &url, &out_path)
                .await
                .unwrap();
            assert_eq!(written, total as u64);
            assert_eq!(mime, "audio/mp4");
            assert_eq!(std::fs::read(&out_path).unwrap(), payload);
            server.await.unwrap();
        });
    }

    #[test]
    fn file_uri_percent_encodes_spaces_and_round_trips_application_support() {
        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("Application Support").join("LumeMusic").join("offline");
        std::fs::create_dir_all(&nested).unwrap();
        let file = nested.join("spotify_track_abc123.m4a");
        std::fs::write(&file, b"audio-bytes").unwrap();

        let uri = to_file_uri(&file);
        assert!(uri.starts_with("file:///"), "expected file:/// URI, got {uri}");
        assert!(
            uri.contains("Application%20Support"),
            "spaces must be RFC 3986 percent-encoded for iOS AVPlayer & Image: {uri}"
        );
        assert!(!uri.contains(' '), "raw spaces break Swift URL(string:): {uri}");

        let round_trip = strip_file_scheme(&uri);
        assert_eq!(round_trip, file);
        assert!(round_trip.is_file());

        // Also test POSIX-style iOS path even when running unit tests on Windows.
        let ios_uri = to_file_uri(Path::new(
            "/var/mobile/Containers/Data/Application/NEW-UUID/Library/Application Support/LumeMusic/offline/sp_1.m4a",
        ));
        assert_eq!(
            ios_uri,
            "file:///var/mobile/Containers/Data/Application/NEW-UUID/Library/Application%20Support/LumeMusic/offline/sp_1.m4a"
        );
    }

    #[test]
    fn relocated_ios_container_offline_track_heals_and_resolves_without_network() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("Application Support").join("LumeMusic");
        let cache_dir = dir.path().join("Caches").join("LumeMusic");

        let core = LumeMobileCore::new(
            data_dir.to_string_lossy().into_owned(),
            cache_dir.to_string_lossy().into_owned(),
        )
        .unwrap();

        let track = Track {
            uid: "spotify:track:reloc12345".into(),
            source: TrackSource::Spotify {
                id: "reloc12345".into(),
            },
            title: "UNETHICAL".into(),
            artists: vec!["Faouzia".into()],
            album: Some("Single".into()),
            duration_ms: 219_000,
            artwork_ref: Some("https://i.scdn.co/image/ab67616d0000b2730000000000000001".into()),
            is_liked: false,
        };

        // Write actual audio + cover into the CURRENT container, while DB stores an OLD iOS UUID path!
        let real_audio = core.offline_audio_path(&track.uid);
        std::fs::write(&real_audio, b"m4a-relocated-audio-bytes").unwrap();
        let real_cover = core.offline_cover_path(&track.uid);
        std::fs::create_dir_all(real_cover.parent().unwrap()).unwrap();
        std::fs::write(&real_cover, b"jpeg-cover-bytes").unwrap();

        let stale_old_ios_path = "/var/mobile/Containers/Data/Application/OLD-UUID-1111/Library/Application Support/LumeMusic/offline/spotify_track_reloc12345.m4a";
        {
            let db = core.db.lock().unwrap();
            db.upsert_offline_track(&track, stale_old_ios_path, 25, "audio/mp4")
                .unwrap();
        }

        // Resolving must NOT hit network, must heal the DB path, and must return percent-encoded file:// URIs!
        let resolved: PlayableStreamDto = serde_json::from_str(
            &core
                .resolve_playable_track_json(serde_json::to_string(&track).unwrap(), false)
                .unwrap(),
        )
        .unwrap();
        assert!(resolved.is_offline);
        assert_eq!(resolved.source_used, PlaybackSourceUsed::LocalFile);
        assert!(resolved.uri.contains("Application%20Support"));
        assert!(!resolved.uri.contains(' '));
        assert!(resolved
            .artwork_uri
            .as_deref()
            .unwrap_or_default()
            .contains("Application%20Support"));

        // Confirm DB record itself was healed to the current container path.
        let healed_rec = core
            .db
            .lock()
            .unwrap()
            .get_offline_track(&track.uid)
            .unwrap()
            .unwrap();
        assert_eq!(PathBuf::from(&healed_rec.file_path), real_audio);

        // Confirm backfill status reports 0 missing covers when cover file exists,
        // and 1 missing when cover file is absent.
        let status_ok: OfflineCoverBackfillDto =
            serde_json::from_str(&core.backfill_offline_covers_json(0).unwrap()).unwrap();
        assert_eq!(status_ok.total_offline, 1);
        assert_eq!(status_ok.remaining, 0);

        std::fs::remove_file(&real_cover).unwrap();
        let status_missing: OfflineCoverBackfillDto =
            serde_json::from_str(&core.backfill_offline_covers_json(0).unwrap()).unwrap();
        assert_eq!(status_missing.total_offline, 1);
        assert_eq!(status_missing.remaining, 1);

        // Deleting must still remove the real audio file even if DB had a stale path.
        {
            let db = core.db.lock().unwrap();
            db.update_offline_track_path(&track.uid, stale_old_ios_path)
                .unwrap();
        }
        core.delete_offline_track(track.uid.clone()).unwrap();
        assert!(!real_audio.exists());
    }

    #[test]
    fn extract_palette_caches_in_memory_and_persists_on_disk_across_restarts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let mut img = image::RgbaImage::new(16, 16);
        for p in img.pixels_mut() {
            *p = image::Rgba([220, 48, 64, 255]);
        }
        let mut png_cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut png_cursor, image::ImageFormat::Png)
            .unwrap();
        let png_bytes = Arc::new(png_cursor.into_inner());
        let hits = Arc::new(AtomicUsize::new(0));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (addr, server_handle) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let body = Arc::clone(&png_bytes);
            let hits_srv = Arc::clone(&hits);
            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    hits_srv.fetch_add(1, Ordering::AcqRel);
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                }
            });
            (addr, handle)
        });

        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data").to_string_lossy().into_owned();
        let cache_dir = dir.path().join("cache").to_string_lossy().into_owned();
        let art_url = format!("http://{addr}/cover.png");

        let core1 = LumeMobileCore::new(data_dir.clone(), cache_dir.clone()).unwrap();
        core1.set_audio_quality("low".into()).unwrap();
        assert_eq!(core1.ytm.audio_quality(), AudioQuality::Low);
        core1.set_audio_quality("high".into()).unwrap();
        assert_eq!(core1.ytm.audio_quality(), AudioQuality::High);

        // 1st call: fetches cover over HTTP once.
        let p1: DynamicPaletteDto =
            serde_json::from_str(&core1.extract_palette_json(art_url.clone()).unwrap()).unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // 2nd call in same process: in-memory cache hit -> 0 extra HTTP requests.
        let p2: DynamicPaletteDto =
            serde_json::from_str(&core1.extract_palette_json(art_url.clone()).unwrap()).unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 1);
        assert_eq!(p1.accent, p2.accent);
        assert_eq!(p1.bg_top, p2.bg_top);

        // 3rd call in a brand-new LumeMobileCore instance (simulating cold app restart):
        // on-disk JSON palette cache hit -> still 0 extra HTTP requests!
        drop(core1);
        let core2 = LumeMobileCore::new(data_dir, cache_dir).unwrap();
        let p3: DynamicPaletteDto =
            serde_json::from_str(&core2.extract_palette_json(art_url).unwrap()).unwrap();
        assert_eq!(
            hits.load(Ordering::Acquire),
            1,
            "cold restart must serve palette from disk cache without hitting network"
        );
        assert_eq!(p1.accent, p3.accent);
        assert_eq!(p1.bg_top, p3.bg_top);

        server_handle.abort();
    }
}
