# Lume Music — Architecture Map

## 1. Module Map
- `crates/lume-core/` — Domain models (`Track`, `Playlist`, `AudioQuality`, `LyricsData`), queue/shuffle/repeat engine, traits.
- `crates/lume-storage/` — SQLite WAL persistence (`db.rs`, `sync.rs`), LRU disk `ArtCache` (`art_cache.rs`), `AppConfig` (`config.toml`), DPAPI token store.
- `crates/lume-providers/` — YouTube Music (`ytm.rs`: InnerTube `VISIONOS` + `rustypipe` + `yt-dlp`), Spotify (`spotify/`: PKCE, Web API, embed/CSV importer, YTM matcher), Local (`lofty`), Lyrics (`LyricsPlus` + `LRCLIB`), E2EE Cloud Sync (`sync.rs`: v2 gzip + AES-256-GCM + `If-None-Match` 304).
- `crates/lume-audio/` — Desktop background audio worker (`engine.rs`), progressive HTTP/`yt-dlp` stream buffer with read-ahead pacing & 300 MiB LRU `AudioStreamCache` (`stream.rs`), native Spotify `librespot` with 300 MiB audio-only cache (`spotify.rs`).
- `crates/lume-ui/` — Windows 11 desktop client (`iced 0.14`, `wgpu`, DirectComposition Acrylic, SMTC).
- `crates/lume-ffi/` — UniFFI 0.28 mobile bridge (`lib.rs`), YouTube fMP4 `moov` duration healer (`mp4_fix.rs`), & iOS 250 MiB cross-quality LRU stream cache + paced `127.0.0.1` Range proxy (`stream_cache.rs`).
- `mobile/` — Expo Router / React Native iOS app (`app/`, `src/context/PlayerContext.tsx`, `modules/lume-core/ios/LumeCoreModule.swift`).
- `sync-relay/` — Cloudflare Workers + D1 zero-knowledge E2EE vault relay with `ETag` / `304 Not Modified` support.

## 2. Shared Services & Helpers (Reuse Before Adding)
- **Artwork URL Downscaling:** `crates/lume-providers/src/spotify/importer.rs::compact_artwork_url` (Rust) & `mobile/src/utils/artworkUrl.ts::optimizeArtworkUrl` (Mobile — thumbnails, blur backdrops `96px`, cellular saver).
- **Audio Quality & Stream Cache:** `lume_core::AudioQuality`, `lume_audio::stream::AudioStreamCache` (Desktop), `lume_ffi::stream_cache::{MobileAudioStreamCache, LocalStreamProxy}` (iOS).
- **Mobile Reactive Selectors:** `usePlaybackProgress()` and `useCellularDataSaver()` (`useSyncExternalStore`) in `PlayerContext.tsx` — keep high-frequency / global flags isolated from list rows.
- **Desktop Track List Cache:** `crates/lume-ui/src/views/track_cache.rs` (`cached_track_arc`, `cached_sorted_playlist`) — reuses `Arc<[Track]>` snapshots and sorted playlist indices across 100ms progress ticks and scroll redraws (`O(1)` per row).

## 3. State Boundaries & Invariants
- **Permanent Offline Audio (`data_dir/offline/<sanitized_uid>.m4a`)** is strictly isolated from temporary **LRU Stream Caches (`cache_dir/stream_audio/`, `cache_dir/audio/`, `cache_dir/librespot/`)**. Clearing stream cache must NEVER touch offline downloads.
- **iOS Container Relocation:** All `file://` URIs must go through `to_file_uri()` (RFC 3986 percent-encoding) and preserve `heal_relocated_offline_paths()`.
- **Cloud Sync State:** `sync_state` (`last_revision`, `local_dirty`) governs `If-None-Match` 304 short-circuiting; `decrypt_snapshot` must remain compatible with both v1 (raw) and v2 (gzip) envelopes.
