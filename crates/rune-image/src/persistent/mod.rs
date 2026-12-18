//! Persistent, bounded, self-verifying blob cache for remote image and media URLs.
//!
//! - **Native & WASI:** Atomic disk store under `AppDirs::cache()/rune-image/<namespace>` (or an
//!   explicit directory via [`PersistentCache::open_dir`]), using 256-bucket lowercase hex
//!   filenames, `symlink_metadata` checks, `rune_core::fs::write_atomic*`, `blake3` payload
//!   integrity verification, LRU eviction, and automatic corrupt-entry removal.
//! - **`wasm32-unknown-unknown` (`web-browser`):** IndexedDB store with the same `RNICACH1`
//!   binary envelope and LRU eviction, falling back gracefully to a bounded in-memory cache when
//!   IndexedDB is unavailable, blocked (e.g. private browsing), or over quota.
//! - **`wasm32-unknown-unknown` (without `web-browser`):** Bounded in-memory store emitting zero
//!   `wasm-bindgen` JS snippets.

#![forbid(unsafe_code)]

mod codec;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod disk;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests;
#[cfg(all(
    all(target_arch = "wasm32", target_os = "unknown"),
    feature = "web-browser"
))]
mod web;

use core::error::Error;
use core::fmt;
use core::time::Duration;
use std::sync::Arc;
#[cfg(all(
    all(target_arch = "wasm32", target_os = "unknown"),
    not(feature = "web-browser")
))]
use std::sync::Mutex;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use codec::MemCache;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use codec::{HEADER_BYTES, MAX_META_STRINGS_BYTES, decode_header};
use codec::{MAX_CONTENT_TYPE_BYTES, MAX_ETAG_BYTES, MAX_LAST_MOD_BYTES, is_valid_ident};
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-browser"
))]
use codec::{decode_entry, encode_entry, key_to_hex};

/// 32-byte content/URL digest key shared with [`crate::ImageId`].
pub type CacheKey = [u8; 32];

/// Derives a deterministic, domain-separated [`CacheKey`] for a remote URL or asset identifier.
pub fn cache_key(url: &str) -> CacheKey {
    let mut h = rune_core::blake3::Hasher::new();
    h.update(b"rune-image-persistent-v1\0");
    h.update(url.as_bytes());
    *h.finalize().as_bytes()
}

/// Derives a deterministic [`CacheKey`] scoped to `scope` (for example a user or session ID) using
/// unambiguous length-prefix framing so distinct `(scope, url)` pairs cannot collide.
pub fn cache_key_scoped(scope: &str, url: &str) -> CacheKey {
    let mut h = rune_core::blake3::Hasher::new();
    h.update(b"rune-image-persistent-scoped-v1\0");
    h.update(&(scope.len() as u64).to_le_bytes());
    h.update(scope.as_bytes());
    h.update(url.as_bytes());
    *h.finalize().as_bytes()
}

pub(crate) fn now_unix_secs() -> u64 {
    rune_core::time::system_now()
        .duration_since(rune_core::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Size, entry-count, TTL, and durability limits for [`PersistentCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistentCacheConfig {
    /// Maximum total stored payload bytes across all entries (default: `64 MiB`).
    pub max_bytes: u64,
    /// Maximum number of stored entries (default: `4,096`).
    pub max_entries: usize,
    /// Maximum payload size for a single entry (default: `16 MiB`).
    pub max_entry_bytes: u64,
    /// Optional fallback TTL used when a response omits `Cache-Control: max-age` / `no-cache`.
    pub default_ttl: Option<Duration>,
    /// When `true`, native writes call `File::sync_all` before renaming (default: `false`).
    pub sync_writes: bool,
}

impl Default for PersistentCacheConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl PersistentCacheConfig {
    /// Creates a config with conservative defaults (`64 MiB`, `4,096` entries, `16 MiB` per entry).
    #[inline]
    pub const fn new() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_entries: 4_096,
            max_entry_bytes: 16 * 1024 * 1024,
            default_ttl: None,
            sync_writes: false,
        }
    }

    #[inline]
    pub const fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    #[inline]
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    #[inline]
    pub const fn with_max_entry_bytes(mut self, max_entry_bytes: u64) -> Self {
        self.max_entry_bytes = max_entry_bytes;
        self
    }

    #[inline]
    pub const fn with_default_ttl(mut self, ttl: Option<Duration>) -> Self {
        self.default_ttl = ttl;
        self
    }

    #[inline]
    pub const fn with_sync_writes(mut self, sync_writes: bool) -> Self {
        self.sync_writes = sync_writes;
        self
    }
}

/// Parsed subset of HTTP `Cache-Control` response directives relevant to caching and revalidation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheControl {
    pub no_store: bool,
    pub no_cache: bool,
    pub must_revalidate: bool,
    pub max_age_secs: Option<u64>,
}

impl CacheControl {
    /// Parses a comma-separated `Cache-Control` header value (ASCII case-insensitive).
    pub fn parse(header: &str) -> Self {
        let mut out = Self::default();
        for raw in header.split(',') {
            let part = raw.trim();
            if part.is_empty() {
                continue;
            }
            let (name, val) = match part.split_once('=') {
                Some((n, v)) => (n.trim(), Some(v.trim().trim_matches('"'))),
                None => (part, None),
            };
            if name.eq_ignore_ascii_case("no-store") {
                out.no_store = true;
            } else if name.eq_ignore_ascii_case("no-cache") {
                out.no_cache = true;
            } else if name.eq_ignore_ascii_case("must-revalidate") {
                out.must_revalidate = true;
            } else if name.eq_ignore_ascii_case("max-age")
                && let Some(v) = val
                && let Ok(secs) = v.parse::<u64>()
            {
                out.max_age_secs = Some(secs);
            }
        }
        out
    }
}

/// Metadata persisted alongside a cached blob for freshness checks and conditional revalidation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CachedMeta {
    pub etag: Option<Arc<str>>,
    pub last_modified: Option<Arc<str>>,
    pub content_type: Option<Arc<str>>,
    pub stored_at_secs: u64,
    pub last_accessed_secs: u64,
    pub expires_at_secs: Option<u64>,
    pub must_revalidate: bool,
}

fn clamp_opt_str(s: Option<&str>, max: usize) -> Option<Arc<str>> {
    let trimmed = s?.trim();
    if trimmed.is_empty() || trimmed.len() > max {
        return None;
    }
    Some(Arc::from(trimmed))
}

impl CachedMeta {
    /// Builds [`CachedMeta`] from HTTP-style headers at the current wall-clock time.
    ///
    /// Returns `None` when `Cache-Control` includes `no-store`.
    pub fn from_headers(
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
        content_type: Option<&str>,
        default_ttl: Option<Duration>,
    ) -> Option<Self> {
        let now = now_unix_secs();
        let cc = cache_control.map(CacheControl::parse).unwrap_or_default();
        if cc.no_store {
            return None;
        }
        let (expires_at_secs, must_revalidate) = if cc.no_cache {
            (Some(now), true)
        } else if let Some(max_age) = cc.max_age_secs {
            (Some(now.saturating_add(max_age)), cc.must_revalidate)
        } else if let Some(ttl) = default_ttl {
            (Some(now.saturating_add(ttl.as_secs())), cc.must_revalidate)
        } else {
            (None, cc.must_revalidate)
        };
        Some(Self {
            etag: clamp_opt_str(etag, MAX_ETAG_BYTES),
            last_modified: clamp_opt_str(last_modified, MAX_LAST_MOD_BYTES),
            content_type: clamp_opt_str(content_type, MAX_CONTENT_TYPE_BYTES),
            stored_at_secs: now,
            last_accessed_secs: now,
            expires_at_secs,
            must_revalidate,
        })
    }

    /// Returns `true` when this entry is still fresh at Unix epoch second `now_secs`.
    #[inline]
    pub const fn is_fresh_at(&self, now_secs: u64) -> bool {
        match self.expires_at_secs {
            Some(exp) => now_secs < exp,
            None => true,
        }
    }

    fn apply_revalidation(
        &mut self,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
        default_ttl: Option<Duration>,
        now: u64,
    ) -> bool {
        let cc = cache_control.map(CacheControl::parse).unwrap_or_default();
        if cc.no_store {
            return false;
        }
        if let Some(e) = clamp_opt_str(etag, MAX_ETAG_BYTES) {
            self.etag = Some(e);
        }
        if let Some(lm) = clamp_opt_str(last_modified, MAX_LAST_MOD_BYTES) {
            self.last_modified = Some(lm);
        }
        self.stored_at_secs = now;
        self.last_accessed_secs = now;
        if cc.no_cache {
            self.expires_at_secs = Some(now);
            self.must_revalidate = true;
        } else if let Some(max_age) = cc.max_age_secs {
            self.expires_at_secs = Some(now.saturating_add(max_age));
            self.must_revalidate = cc.must_revalidate;
        } else if let Some(ttl) = default_ttl {
            self.expires_at_secs = Some(now.saturating_add(ttl.as_secs()));
            self.must_revalidate = cc.must_revalidate;
        }
        true
    }
}

/// Verified blob and metadata read back from [`PersistentCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedEntry {
    pub bytes: Arc<[u8]>,
    pub meta: CachedMeta,
}

/// Snapshot of occupancy and lifetime counters for a [`PersistentCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PersistentCacheStats {
    pub entries: usize,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub corruptions: u64,
}

/// Conditional request metadata supplied to a caller's fetcher by `ImageCache::fetch_persistent*`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConditionalRequest {
    /// Maximum encoded byte length allowed by the request's [`crate::ImageLimits`].
    pub max_bytes: usize,
    /// Cached `ETag` validator when revalidating a stale entry (`If-None-Match`).
    pub etag: Option<Arc<str>>,
    /// Cached `Last-Modified` validator when revalidating a stale entry (`If-Modified-Since`).
    pub last_modified: Option<Arc<str>>,
}

/// Outcome returned by a caller-supplied conditional fetcher.
#[derive(Clone, Debug)]
pub enum FetchResponse {
    /// Origin confirmed the cached bytes are still valid (HTTP `304 Not Modified`).
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
        cache_control: Option<String>,
    },
    /// Origin returned fresh encoded payload bytes (HTTP `200 OK`).
    Fresh {
        bytes: Arc<[u8]>,
        etag: Option<String>,
        last_modified: Option<String>,
        cache_control: Option<String>,
        content_type: Option<String>,
    },
}

/// Error returned when opening or writing to a [`PersistentCache`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistentCacheError {
    /// `app_id` or `namespace` was empty, over 64 bytes, or contained disallowed characters.
    InvalidNamespace,
    /// Persistent storage could not be initialized on this host.
    Unavailable(String),
    /// The entry payload exceeded the configured byte limit.
    EntryTooLarge { bytes: u64, limit: u64 },
    /// An underlying filesystem or storage I/O error occurred.
    Io(String),
}

impl fmt::Display for PersistentCacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidNamespace => {
                f.write_str("cache app_id and namespace must be 1..=64 ASCII [A-Za-z0-9._-] bytes")
            }
            Self::Unavailable(msg) => write!(f, "persistent cache unavailable: {msg}"),
            Self::EntryTooLarge { bytes, limit } => {
                write!(
                    f,
                    "cache entry ({bytes} bytes) exceeds limit ({limit} bytes)"
                )
            }
            Self::Io(msg) => write!(f, "persistent cache I/O error: {msg}"),
        }
    }
}

impl Error for PersistentCacheError {}

#[derive(Clone)]
enum Store {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Disk(disk::DiskStore),
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    Web(web::WebStore),
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        not(feature = "web-browser")
    ))]
    Mem(Arc<Mutex<(MemCache, u64, u64)>>),
}

/// Thread-safe handle to a bounded persistent cache for encoded remote image/media blobs.
#[derive(Clone)]
pub struct PersistentCache {
    config: PersistentCacheConfig,
    store: Store,
}

impl fmt::Debug for PersistentCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistentCache")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl PersistentCache {
    /// Opens a persistent cache scoped to `(app_id, namespace)` (stored under
    /// `AppDirs::cache()/rune-image/<namespace>` natively, or IndexedDB on browser `wasm32`).
    pub fn open(
        app_id: &str,
        namespace: &str,
        config: PersistentCacheConfig,
    ) -> Result<Self, PersistentCacheError> {
        if !is_valid_ident(app_id) || !is_valid_ident(namespace) {
            return Err(PersistentCacheError::InvalidNamespace);
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let dirs = rune_core::dirs::AppDirs::new(app_id).ok_or_else(|| {
                PersistentCacheError::Unavailable("could not resolve system cache directory".into())
            })?;
            Self::open_dir(dirs.cache().join("rune-image").join(namespace), config)
        }
        #[cfg(all(
            all(target_arch = "wasm32", target_os = "unknown"),
            feature = "web-browser"
        ))]
        {
            Ok(Self {
                config,
                store: Store::Web(web::WebStore::open(app_id, namespace, config)),
            })
        }
        #[cfg(all(
            all(target_arch = "wasm32", target_os = "unknown"),
            not(feature = "web-browser")
        ))]
        {
            Ok(Self {
                config,
                store: Store::Mem(Arc::new(Mutex::new((MemCache::default(), 0, 0)))),
            })
        }
    }

    /// Opens a native persistent disk cache rooted at `dir` (rejecting symlink roots).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn open_dir(
        dir: impl Into<std::path::PathBuf>,
        config: PersistentCacheConfig,
    ) -> Result<Self, PersistentCacheError> {
        Ok(Self {
            config,
            store: Store::Disk(disk::DiskStore::open(dir.into(), config)?),
        })
    }

    #[inline]
    pub const fn config(&self) -> &PersistentCacheConfig {
        &self.config
    }

    fn check_put_len(&self, len: u64) -> Result<bool, PersistentCacheError> {
        if len > self.config.max_entry_bytes {
            return Err(PersistentCacheError::EntryTooLarge {
                bytes: len,
                limit: self.config.max_entry_bytes,
            });
        }
        if self.config.max_bytes == 0 || self.config.max_entries == 0 {
            return Ok(false);
        }
        if len > self.config.max_bytes {
            return Err(PersistentCacheError::EntryTooLarge {
                bytes: len,
                limit: self.config.max_bytes,
            });
        }
        Ok(true)
    }

    pub fn stats(&self) -> PersistentCacheStats {
        match &self.store {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Store::Disk(d) => d.stats(),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            Store::Web(w) => w.stats(),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                not(feature = "web-browser")
            ))]
            Store::Mem(m) => {
                let g = m.lock().unwrap_or_else(|e| e.into_inner());
                PersistentCacheStats {
                    entries: g.0.map.len(),
                    bytes: g.0.total_bytes,
                    hits: g.1,
                    misses: g.2,
                    evictions: g.0.evictions,
                    corruptions: 0,
                }
            }
        }
    }

    /// Reads a verified entry for `key`, returning `None` on miss or after removing a corrupt file.
    /// On browser `wasm32`, checks only the synchronous in-memory fallback; call `get_async` to
    /// read IndexedDB.
    pub fn get(&self, key: CacheKey) -> Option<CachedEntry> {
        match &self.store {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Store::Disk(d) => d.get(key),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            Store::Web(w) => w.get_sync(key),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                not(feature = "web-browser")
            ))]
            Store::Mem(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                match g.0.get(key) {
                    Some(e) => {
                        g.1 = g.1.saturating_add(1);
                        Some(e)
                    }
                    None => {
                        g.2 = g.2.saturating_add(1);
                        None
                    }
                }
            }
        }
    }

    /// Atomically stores `bytes` and `meta` under `key`, evicting oldest LRU entries as needed.
    /// Returns `Ok(false)` when the cache capacity is configured to `0`.
    pub fn put(
        &self,
        key: CacheKey,
        bytes: &[u8],
        meta: CachedMeta,
    ) -> Result<bool, PersistentCacheError> {
        if !self.check_put_len(bytes.len() as u64)? {
            return Ok(false);
        }
        match &self.store {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Store::Disk(d) => d.put(key, bytes, &meta),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            Store::Web(w) => {
                w.put_sync(key, bytes, meta);
                Ok(true)
            }
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                not(feature = "web-browser")
            ))]
            Store::Mem(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                let entry = CachedEntry {
                    bytes: Arc::from(bytes),
                    meta,
                };
                g.0.put(key, entry, self.config);
                Ok(true)
            }
        }
    }

    /// Refreshes metadata on an existing entry after an HTTP `304 Not Modified` revalidation.
    pub fn touch_meta(
        &self,
        key: CacheKey,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
    ) -> Result<bool, PersistentCacheError> {
        match &self.store {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Store::Disk(d) => d.touch_meta(key, etag, last_modified, cache_control),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            Store::Web(w) => Ok(w.touch_meta_sync(key, etag, last_modified, cache_control)),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                not(feature = "web-browser")
            ))]
            Store::Mem(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                let Some(mut entry) = g.0.get(key) else {
                    return Ok(false);
                };
                if !entry.meta.apply_revalidation(
                    etag,
                    last_modified,
                    cache_control,
                    self.config.default_ttl,
                    now_unix_secs(),
                ) {
                    g.0.remove(key);
                    return Ok(false);
                }
                g.0.put(key, entry, self.config);
                Ok(true)
            }
        }
    }

    /// Removes `key` from the cache, returning `true` if an entry was present.
    pub fn remove(&self, key: CacheKey) -> bool {
        match &self.store {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Store::Disk(d) => d.remove(key),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            Store::Web(w) => w.remove_sync(key),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                not(feature = "web-browser")
            ))]
            Store::Mem(m) => m.lock().unwrap_or_else(|e| e.into_inner()).0.remove(key),
        }
    }

    /// Removes all entries from the cache.
    pub fn clear(&self) -> Result<(), PersistentCacheError> {
        match &self.store {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Store::Disk(d) => d.clear(),
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            Store::Web(w) => {
                w.clear_sync();
                Ok(())
            }
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                not(feature = "web-browser")
            ))]
            Store::Mem(m) => {
                m.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
                Ok(())
            }
        }
    }

    /// Reads a verified entry from IndexedDB on browser `wasm32` (falling back to memory).
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    pub async fn get_async(&self, key: CacheKey) -> Option<CachedEntry> {
        let Store::Web(w) = &self.store;
        w.get_async(key).await
    }

    /// Writes `bytes` and `meta` to IndexedDB on browser `wasm32` (falling back to memory).
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    pub async fn put_async(
        &self,
        key: CacheKey,
        bytes: &[u8],
        meta: CachedMeta,
    ) -> Result<bool, PersistentCacheError> {
        if !self.check_put_len(bytes.len() as u64)? {
            return Ok(false);
        }
        let Store::Web(w) = &self.store;
        Ok(w.put_async(key, bytes, meta).await)
    }

    /// Refreshes metadata on an existing IndexedDB entry after `304 Not Modified`.
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    pub async fn touch_meta_async(
        &self,
        key: CacheKey,
        etag: Option<&str>,
        last_modified: Option<&str>,
        cache_control: Option<&str>,
    ) -> bool {
        let Store::Web(w) = &self.store;
        w.touch_meta_async(key, etag, last_modified, cache_control)
            .await
    }

    /// Removes `key` from IndexedDB on browser `wasm32`.
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    pub async fn remove_async(&self, key: CacheKey) -> bool {
        let Store::Web(w) = &self.store;
        w.remove_async(key).await
    }

    /// Clears all entries from IndexedDB on browser `wasm32`.
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    pub async fn clear_async(&self) {
        let Store::Web(w) = &self.store;
        w.clear_async().await;
    }
}
