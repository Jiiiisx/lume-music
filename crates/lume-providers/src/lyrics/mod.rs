pub mod lrc;
pub mod lrclib;
pub mod lyricsplus;
pub mod ttml;

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use lume_core::{CoreError, LyricsData, Track, TrackSource};
use lume_storage::{Database, LyricsCacheLookup};

use crate::local::{find_sidecar_lrc, find_sidecar_ttml, read_embedded_lyrics};
use crate::spotify::clean_track_title;
pub use lrc::parse_lrc;
pub use lrclib::LrclibClient;
pub use lyricsplus::{
    join_syllable_words_text, parse_lyricsplus_json, LyricsPlusClient, DEFAULT_LYRICSPLUS_BASES,
};
pub use ttml::parse_ttml;

/// Maximum allowed duration difference (ms) between a remote lyrics candidate and the playing track.
pub(crate) const MAX_LYRICS_DURATION_DIFF_MS: u64 = 10_000;

const VERSION_MISMATCH_KEYWORDS: &[&str] = &[
    "live",
    "cover",
    "karaoke",
    "remix",
    "acoustic",
    "unplugged",
    "slowed",
    "sped up",
    "speed up",
    "nightcore",
    "instrumental",
    "off vocal",
    "minus one",
    "8d",
    "lofi",
    "lo-fi",
];

fn has_latin_letters(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

fn compact_alnum(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn tokenize_normalized(s: &str) -> HashSet<String> {
    let cleaned = s.replace(['\'', '’', '`'], "");
    cleaned
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn strip_parenthetical_and_dash_subtitle(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut paren_depth = 0usize;
    let mut brack_depth = 0usize;
    for ch in s.chars() {
        match ch {
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '[' => brack_depth += 1,
            ']' => brack_depth = brack_depth.saturating_sub(1),
            _ if paren_depth == 0 && brack_depth == 0 => out.push(ch),
            _ => {}
        }
    }
    if let Some((head, _)) = out.split_once(" - ") {
        if !head.trim().is_empty() {
            out = head.to_string();
        }
    }
    if let Some((head, _)) = out.split_once(" | ") {
        if !head.trim().is_empty() {
            out = head.to_string();
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn contains_version_keyword(haystack_lower: &str, kw: &str) -> bool {
    if kw.contains(' ') || kw.contains('-') {
        return haystack_lower.contains(kw);
    }
    haystack_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == kw)
}

fn is_meaningful_artist_name(artist: &str) -> bool {
    let t = artist.trim();
    !t.is_empty()
        && !t.eq_ignore_ascii_case("unknown artist")
        && !t.eq_ignore_ascii_case("various artists")
}

/// Validates whether a remote lyrics candidate's metadata actually matches the requested `track`.
///
/// Rejects wrong-song fuzzy matches (e.g., LyricsPlus/lrc.red matching a different track from the
/// same album such as `"Saranghapnida (Indonesian Version)"` when searching for `"Terpukau"`),
/// wrong artists, unintended Live/Remix/Karaoke versions, and large duration mismatches, while
/// tolerating legitimate localized/transliterated artist names (e.g. `"トゥルス"` for `"Tulus"`).
pub(crate) fn lyrics_metadata_matches(
    track: &Track,
    cand_title: Option<&str>,
    cand_artist: Option<&str>,
    cand_duration_ms: Option<u64>,
) -> bool {
    if let Some(dur_ms) = cand_duration_ms.filter(|&d| d > 0) {
        if track.duration_ms > 0 && dur_ms.abs_diff(track.duration_ms) > MAX_LYRICS_DURATION_DIFF_MS
        {
            return false;
        }
    }

    let req_title_clean = clean_track_title(&track.title);
    let req_title_core = strip_parenthetical_and_dash_subtitle(&req_title_clean);
    let req_title_core_str = if req_title_core.is_empty() {
        req_title_clean.as_str()
    } else {
        req_title_core.as_str()
    };

    let mut title_strongly_matched = false;
    let mut title_cross_script = false;

    if let Some(raw_ct) = cand_title.map(str::trim).filter(|s| !s.is_empty()) {
        // Reject unintended arrangement variants (Live / Remix / Karaoke / Acoustic / Slowed)
        // that have completely different vocal timings from the studio recording.
        let req_context_lower = match &track.album {
            Some(alb) if !alb.is_empty() => format!("{} {}", track.title, alb).to_lowercase(),
            _ => track.title.to_lowercase(),
        };
        let cand_lower = raw_ct.to_lowercase();
        for kw in VERSION_MISMATCH_KEYWORDS {
            if contains_version_keyword(&cand_lower, kw)
                && !contains_version_keyword(&req_context_lower, kw)
            {
                return false;
            }
        }

        let cand_clean = clean_track_title(raw_ct);
        let cand_core = strip_parenthetical_and_dash_subtitle(&cand_clean);
        let cand_core_str = if cand_core.is_empty() {
            cand_clean.as_str()
        } else {
            cand_core.as_str()
        };

        let same_script = has_latin_letters(req_title_core_str) == has_latin_letters(cand_core_str);
        if same_script {
            let req_toks = tokenize_normalized(req_title_core_str);
            let cand_toks = tokenize_normalized(cand_core_str);
            let req_compact = compact_alnum(req_title_core_str);
            let cand_compact = compact_alnum(cand_core_str);

            let compact_match = !req_compact.is_empty()
                && !cand_compact.is_empty()
                && (req_compact == cand_compact
                    || (req_compact.len().min(cand_compact.len()) >= 4
                        && (req_compact.contains(&cand_compact)
                            || cand_compact.contains(&req_compact))));

            let token_match = if !req_toks.is_empty() && !cand_toks.is_empty() {
                let inter = req_toks.intersection(&cand_toks).count();
                let min_len = req_toks.len().min(cand_toks.len());
                let max_len = req_toks.len().max(cand_toks.len());
                inter > 0
                    && ((inter as f32 / min_len as f32) >= 0.5)
                    && (req_toks.is_subset(&cand_toks)
                        || cand_toks.is_subset(&req_toks)
                        || (inter as f32 / max_len as f32) >= 0.34)
            } else {
                false
            };

            if !compact_match && !token_match {
                return false;
            }
            title_strongly_matched = true;
        } else {
            title_cross_script = true;
        }
    }

    let meaningful_artists: Vec<&str> = track
        .artists
        .iter()
        .map(String::as_str)
        .filter(|a| is_meaningful_artist_name(a))
        .collect();

    let mut artist_matched = false;
    if let Some(raw_ca) = cand_artist.map(str::trim).filter(|s| !s.is_empty()) {
        if !meaningful_artists.is_empty() {
            let req_artist_joined = meaningful_artists.join(" ");
            let same_script = has_latin_letters(&req_artist_joined) == has_latin_letters(raw_ca);
            if same_script {
                let req_toks = tokenize_normalized(&req_artist_joined);
                let cand_toks = tokenize_normalized(raw_ca);
                let cand_compact = compact_alnum(raw_ca);
                let token_overlap = req_toks.intersection(&cand_toks).next().is_some();
                let compact_overlap = meaningful_artists.iter().any(|a| {
                    let rc = compact_alnum(a);
                    rc.len() >= 2
                        && cand_compact.len() >= 2
                        && (cand_compact.contains(&rc) || rc.contains(&cand_compact))
                });
                if !token_overlap && !compact_overlap {
                    return false;
                }
                artist_matched = true;
            } else if !title_strongly_matched {
                // Allow transliterated/localized artist names (e.g. "トゥルス" for "Tulus") only
                // when the title itself already matched strongly.
                return false;
            }
        }
    }

    if title_cross_script {
        if !artist_matched {
            return false;
        }
        if let Some(dur_ms) = cand_duration_ms.filter(|&d| d > 0) {
            if track.duration_ms > 0 && dur_ms.abs_diff(track.duration_ms) > 6_000 {
                return false;
            }
        }
    }

    true
}

/// Identifies legacy line-only `lrc.red` cache entries saved prior to metadata validation,
/// which may contain wrong-song fuzzy matches (e.g. album-name collisions) and should be
/// revalidated once through the validated LyricsPlus -> LRCLIB chain.
pub fn is_unvalidated_legacy_lrc_red(data: &LyricsData) -> bool {
    !data.has_native_syllables() && data.provider.eq_ignore_ascii_case("lrc.red")
}

fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Multi-step lyrics resolver:
/// SQLite cache -> local sidecar/embedded -> LyricsPlus (Apple/Musixmatch syllable-synced) -> LRCLIB.
#[derive(Debug, Clone)]
pub struct ChainedLyricsProvider {
    lyricsplus: Option<LyricsPlusClient>,
    lrclib: LrclibClient,
}

impl ChainedLyricsProvider {
    pub fn new(lrclib_base_url: String) -> Self {
        Self {
            lyricsplus: Some(LyricsPlusClient::default_public()),
            lrclib: LrclibClient::new(lrclib_base_url),
        }
    }

    pub fn with_lyricsplus_bases(lrclib_base_url: String, lyricsplus_bases: Vec<String>) -> Self {
        Self {
            lyricsplus: (!lyricsplus_bases.is_empty())
                .then(|| LyricsPlusClient::new(lyricsplus_bases)),
            lrclib: LrclibClient::new(lrclib_base_url),
        }
    }

    pub async fn fetch(
        &self,
        track: &Track,
        db: &Database,
        force_refresh: bool,
    ) -> Result<Option<LyricsData>, CoreError> {
        let now = now_epoch_s();

        if !force_refresh {
            match db
                .get_cached_lyrics(&track.uid, now)
                .map_err(|e| CoreError::Storage(e.to_string()))?
            {
                LyricsCacheLookup::Hit(data) => {
                    if !is_unvalidated_legacy_lrc_red(&data) {
                        return Ok(Some(data));
                    }
                }
                LyricsCacheLookup::NegativeHit => return Ok(None),
                LyricsCacheLookup::Miss => {}
            }
        }

        if let TrackSource::Local { path } = &track.source {
            if let Some(ttml_path) = find_sidecar_ttml(path) {
                if let Ok(raw) = std::fs::read_to_string(&ttml_path) {
                    let parsed = parse_ttml(&raw, "sidecar_ttml");
                    if !parsed.synced.is_empty() || parsed.plain.is_some() {
                        db.put_cached_lyrics(&track.uid, &parsed, now)
                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                        return Ok(Some(parsed));
                    }
                }
            }

            if let Some(lrc_path) = find_sidecar_lrc(path) {
                if let Ok(raw) = std::fs::read_to_string(&lrc_path) {
                    let parsed = parse_lrc(&raw, "sidecar_lrc");
                    if !parsed.synced.is_empty() || parsed.plain.is_some() {
                        db.put_cached_lyrics(&track.uid, &parsed, now)
                            .map_err(|e| CoreError::Storage(e.to_string()))?;
                        return Ok(Some(parsed));
                    }
                }
            }

            if let Some(embedded_raw) = read_embedded_lyrics(path) {
                let parsed = parse_lrc(&embedded_raw, "embedded");
                if !parsed.synced.is_empty() || parsed.plain.is_some() {
                    db.put_cached_lyrics(&track.uid, &parsed, now)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    return Ok(Some(parsed));
                }
            }
        }

        // Try syllable-synced LyricsPlus first (Apple Music TTML / Musixmatch Word / QQ).
        let mut lyricsplus_line_fallback: Option<LyricsData> = None;
        if let Some(lp) = &self.lyricsplus {
            if let Ok(Some(data)) = lp.fetch(track).await {
                if data.has_native_syllables() {
                    db.put_cached_lyrics(&track.uid, &data, now)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    return Ok(Some(data));
                }
                // Prefer synced Apple/LyricsPlus line data that includes exact per-line `end_ms`
                // over LRCLIB (which lacks end timestamps), falling back to LRCLIB otherwise.
                if data.synced.iter().any(|l| l.end_ms.is_some()) {
                    db.put_cached_lyrics(&track.uid, &data, now)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    return Ok(Some(data));
                }
                lyricsplus_line_fallback = Some(data);
            }
        }

        match self.lrclib.fetch(track).await {
            Ok(Some(data)) => {
                db.put_cached_lyrics(&track.uid, &data, now)
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(Some(data))
            }
            Ok(None) => {
                if let Some(lp_data) = lyricsplus_line_fallback {
                    db.put_cached_lyrics(&track.uid, &lp_data, now)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    return Ok(Some(lp_data));
                }
                db.put_negative_lyrics_hit(&track.uid, now)
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(None)
            }
            Err(err) => {
                if let Some(lp_data) = lyricsplus_line_fallback {
                    db.put_cached_lyrics(&track.uid, &lp_data, now)
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    return Ok(Some(lp_data));
                }
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lume_core::LyricsLine;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_track(id: &str) -> Track {
        let source = TrackSource::Spotify { id: id.into() };
        Track {
            uid: source.canonical_uid(),
            source,
            title: "Song Title".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration_ms: 200_000,
            artwork_ref: None,
            is_liked: false,
        }
    }

    #[tokio::test]
    async fn chained_provider_returns_sqlite_cache_hit_without_http() {
        let db = Database::open_in_memory().unwrap();
        let track = sample_track("cached_1");
        let cached = LyricsData {
            synced: vec![LyricsLine {
                time_ms: 5000,
                end_ms: None,
                text: "From SQLite".into(),
                words: None,
                opposite_aligned: false,
                is_background: false,
            }],
            plain: Some("From SQLite".into()),
            provider: "lrclib".into(),
        };
        db.put_cached_lyrics(&track.uid, &cached, now_epoch_s())
            .unwrap();

        // Closed/unreachable port proves no HTTP request is made on cache hit.
        let provider = ChainedLyricsProvider::with_lyricsplus_bases("http://127.0.0.1:9".into(), Vec::new());
        let got = provider.fetch(&track, &db, false).await.unwrap();
        assert_eq!(got, Some(cached));
    }

    #[tokio::test]
    async fn chained_provider_respects_24h_negative_cache_unless_force_refresh() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"syncedLyrics":"[00:01.00]Refreshed","plainLyrics":"Refreshed","duration":200}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let db = Database::open_in_memory().unwrap();
        let track = sample_track("neg_1");
        db.put_negative_lyrics_hit(&track.uid, now_epoch_s())
            .unwrap();

        let provider = ChainedLyricsProvider::with_lyricsplus_bases(format!("http://{addr}"), Vec::new());
        // Without force_refresh, returns None immediately from negative cache.
        assert_eq!(provider.fetch(&track, &db, false).await.unwrap(), None);

        // With force_refresh = true, bypasses negative cache and hits server.
        let refreshed = provider.fetch(&track, &db, true).await.unwrap().unwrap();
        assert_eq!(refreshed.synced[0].text, "Refreshed");
        server.await.unwrap();
    }
}
