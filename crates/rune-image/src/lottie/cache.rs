//! [`LottieCache`]: content-addressed and pre-keyed off-UI-thread Lottie (`.json` / `.lottie`)
//! loader with `Weak` active-handle deduplication, bounded LRU retention, embedded raster image
//! decoding via [`ImageCache`](crate::ImageCache), and `Waker` notifications.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

use rune_core::{DotLottieLimits, LottieError, LottieImageAsset, Waker};

use crate::decode::hash_limits;
use crate::ImageCache;

use super::config::{LottieCacheConfig, LottieCacheStats};
use super::handle::{Lottie, LottieId, State};
use super::key::{hash_dotlottie_limits, hash_opt_str, immediate_error, url_cache_id};
use super::url::{LottieUrlPolicy, LottieUrlTarget};
use super::worker::{LoadInput, LoadSpec, spawn_load};

/// Rust-heap gauge tracking parsed animation CPU bytes retained strongly in [`LottieCache`]'s
/// bounded LRU (excluding `ImageCache`-owned embedded raster bytes tracked in `rune.image.caches`,
/// pending loads, and uncached mounted entries outside the LRU).
pub(super) static LOTTIE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.image.lottie");

const MIN_SWEEP_INTERVAL: usize = 64;
const SWEEP_DIVISOR: usize = 8;

/// Maximum unmounted (`strong_count == 1`) LRU bytes retained across [`LottieCache::trim_unused`]
/// (`4 MiB`).
const TRIM_UNUSED_MAX_BYTES: usize = 4 * 1024 * 1024;

struct LruSlot {
    /// Retained strongly so `weak_map` upgrades succeed while resident in the LRU.
    _state: Arc<State>,
    /// Total budget bytes (parsed animation + embedded decoded raster budget) for LRU eviction.
    bytes: usize,
    /// Animation-only bytes leased into `rune.image.lottie` (disjoint from `rune.image.caches`).
    gauge_bytes: usize,
    last_used: u64,
}

pub(crate) struct CacheInner {
    weak_map: HashMap<LottieId, Weak<State>>,
    lru: HashMap<LottieId, LruSlot>,
    lru_bytes: usize,
    lru_gauge_bytes: usize,
    gauge: procwatch::Lease,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
    inserts_since_sweep: usize,
}

impl CacheInner {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            weak_map: HashMap::new(),
            lru: HashMap::new(),
            lru_bytes: 0,
            lru_gauge_bytes: 0,
            gauge: procwatch::Lease::empty(&LOTTIE_GAUGE),
            tick: 0,
            max_entries,
            max_bytes,
            hits: 0,
            misses: 0,
            evictions: 0,
            inserts_since_sweep: 0,
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.lru_gauge_bytes);
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn lookup_hit(&mut self, id: &LottieId) -> Option<Lottie> {
        let state = self.weak_map.get(id).and_then(Weak::upgrade)?;
        let tick = self.next_tick();
        if let Some(slot) = self.lru.get_mut(id) {
            slot.last_used = tick;
        }
        self.hits = self.hits.saturating_add(1);
        Some(Lottie::new(state))
    }

    fn insert_weak(&mut self, id: LottieId, state: Weak<State>) {
        self.inserts_since_sweep = self.inserts_since_sweep.saturating_add(1);
        let threshold = (self.weak_map.len() / SWEEP_DIVISOR).max(MIN_SWEEP_INTERVAL);
        if self.inserts_since_sweep >= threshold {
            self.weak_map.retain(|_, v| v.strong_count() > 0);
            let max_cap = self
                .weak_map
                .len()
                .saturating_mul(4)
                .max(MIN_SWEEP_INTERVAL * 4);
            if self.weak_map.capacity() > max_cap {
                self.weak_map
                    .shrink_to(self.weak_map.len().saturating_mul(2).max(MIN_SWEEP_INTERVAL));
            }
            self.inserts_since_sweep = 0;
        }
        self.weak_map.insert(id, state);
        self.misses = self.misses.saturating_add(1);
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(super) fn retain_in_lru(&mut self, id: LottieId, state: Arc<State>, bytes: usize) {
        self.retain_in_lru_with_gauge(id, state, bytes, bytes);
    }

    pub(super) fn retain_in_lru_with_gauge(&mut self, id: LottieId, state: Arc<State>, bytes: usize, gauge_bytes: usize) {
        if let Some(prev) = self.lru.remove(&id) {
            self.lru_bytes = self.lru_bytes.saturating_sub(prev.bytes);
            self.lru_gauge_bytes = self.lru_gauge_bytes.saturating_sub(prev.gauge_bytes);
        }
        if self.max_entries == 0 || self.max_bytes == 0 || bytes > self.max_bytes {
            self.sync_gauge();
            return;
        }
        let last_used = self.next_tick();
        self.lru_bytes = self.lru_bytes.saturating_add(bytes);
        self.lru_gauge_bytes = self.lru_gauge_bytes.saturating_add(gauge_bytes);
        self.lru.insert(id, LruSlot { _state: state, bytes, gauge_bytes, last_used });
        self.evict_to_budget(Some(id));
    }

    fn evict_to_budget(&mut self, protect: Option<LottieId>) {
        while self.lru.len() > self.max_entries || self.lru_bytes > self.max_bytes {
            let victim = self
                .lru
                .iter()
                .filter(|(k, _)| Some(**k) != protect)
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(k, _)| *k);
            let Some(victim_id) = victim else {
                break;
            };
            if let Some(removed) = self.lru.remove(&victim_id) {
                self.lru_bytes = self.lru_bytes.saturating_sub(removed.bytes);
                self.lru_gauge_bytes = self.lru_gauge_bytes.saturating_sub(removed.gauge_bytes);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        self.sync_gauge();
    }

    fn evict(&mut self, id: LottieId) -> bool {
        let mut removed = false;
        if let Some(slot) = self.lru.remove(&id) {
            self.lru_bytes = self.lru_bytes.saturating_sub(slot.bytes);
            self.lru_gauge_bytes = self.lru_gauge_bytes.saturating_sub(slot.gauge_bytes);
            self.sync_gauge();
            removed = true;
        }
        if self.weak_map.remove(&id).is_some() {
            removed = true;
        }
        removed
    }

    fn clear(&mut self) {
        self.lru.clear();
        self.lru_bytes = 0;
        self.lru_gauge_bytes = 0;
        self.weak_map.clear();
        self.inserts_since_sweep = 0;
        self.sync_gauge();
    }

    fn rest(&mut self) {
        let mut kept_bytes = 0usize;
        let mut kept_gauge_bytes = 0usize;
        let mut evicted = 0u64;
        self.lru.retain(|_, slot| {
            if Arc::strong_count(&slot._state) == 1 {
                evicted = evicted.saturating_add(1);
                false
            } else {
                kept_bytes = kept_bytes.saturating_add(slot.bytes);
                kept_gauge_bytes = kept_gauge_bytes.saturating_add(slot.gauge_bytes);
                true
            }
        });
        self.lru_bytes = kept_bytes;
        self.lru_gauge_bytes = kept_gauge_bytes;
        self.evictions = self.evictions.saturating_add(evicted);
        self.lru.shrink_to_fit();
        self.weak_map.retain(|_, v| v.strong_count() > 0);
        self.weak_map.shrink_to_fit();
        self.inserts_since_sweep = 0;
        self.sync_gauge();
    }

    fn trim_unused(&mut self) {
        self.trim_unused_to(TRIM_UNUSED_MAX_BYTES);
    }

    fn trim_unused_to(&mut self, max_unmounted_bytes: usize) {
        let mut unmounted_bytes: usize = self
            .lru
            .values()
            .filter(|slot| Arc::strong_count(&slot._state) == 1)
            .map(|slot| slot.bytes)
            .fold(0usize, usize::saturating_add);
        while unmounted_bytes > max_unmounted_bytes {
            let victim = self
                .lru
                .iter()
                .filter(|(_, slot)| Arc::strong_count(&slot._state) == 1)
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(k, _)| *k);
            let Some(victim_id) = victim else {
                break;
            };
            if let Some(removed) = self.lru.remove(&victim_id) {
                self.lru_bytes = self.lru_bytes.saturating_sub(removed.bytes);
                self.lru_gauge_bytes = self.lru_gauge_bytes.saturating_sub(removed.gauge_bytes);
                unmounted_bytes = unmounted_bytes.saturating_sub(removed.bytes);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        self.weak_map.retain(|_, v| v.strong_count() > 0);
        let max_weak_cap = self
            .weak_map
            .len()
            .saturating_mul(4)
            .max(MIN_SWEEP_INTERVAL * 4);
        if self.weak_map.capacity() > max_weak_cap {
            self.weak_map
                .shrink_to(self.weak_map.len().saturating_mul(2).max(MIN_SWEEP_INTERVAL));
        }
        let max_lru_cap = self.lru.len().saturating_mul(4).max(MIN_SWEEP_INTERVAL);
        if self.lru.capacity() > max_lru_cap {
            self.lru
                .shrink_to(self.lru.len().saturating_mul(2).max(16));
        }
        self.inserts_since_sweep = 0;
        self.sync_gauge();
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(super) fn weak_map_len(&self) -> usize {
        self.weak_map.len()
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(super) fn insert_weak_for_test(&mut self, id: LottieId, state: Weak<State>) {
        self.weak_map.insert(id, state);
    }

    fn stats(&self) -> LottieCacheStats {
        let live_entries = self
            .weak_map
            .values()
            .filter(|w| w.strong_count() > 0)
            .count();
        LottieCacheStats {
            live_entries,
            lru_entries: self.lru.len(),
            lru_bytes: self.lru_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }
}

/// Content-addressed and pre-keyed Lottie (`.json` / `.lottie`) loader and bounded LRU cache.
///
/// Construct once during app setup with `AppSpec::setup`'s [`Waker`]. Multiple elements showing
/// the same animation share one parsed [`LottieAnimation`] and one set of decoded embedded
/// [`Image`] handles; dropping all handles before background parsing begins cancels the work and
/// never wakes the app.
pub struct LottieCache {
    pub(crate) inner: Arc<Mutex<CacheInner>>,
    images: Arc<ImageCache>,
    waker: Waker,
    config: LottieCacheConfig,
}

impl LottieCache {
    /// Creates a [`LottieCache`] with default [`LottieCacheConfig`] and an internal [`ImageCache`]
    /// sharing `waker`.
    pub fn new(waker: Waker) -> Self {
        Self::with_config(waker, LottieCacheConfig::default())
    }

    /// Creates a [`LottieCache`] with explicit [`LottieCacheConfig`].
    pub fn with_config(waker: Waker, config: LottieCacheConfig) -> Self {
        let images = Arc::new(ImageCache::new(waker.clone()));
        Self::with_image_cache(waker, images, config)
    }

    /// Creates a [`LottieCache`] sharing an existing [`ImageCache`] so embedded and external
    /// Lottie image assets deduplicate against the rest of the app's raster cache.
    pub fn with_image_cache(
        waker: Waker,
        images: Arc<ImageCache>,
        config: LottieCacheConfig,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner::new(
                config.max_entries,
                config.max_bytes,
            ))),
            images,
            waker,
            config,
        }
    }

    /// The [`ImageCache`] used to decode embedded and resolved Lottie raster images.
    #[inline]
    pub fn image_cache(&self) -> &Arc<ImageCache> {
        &self.images
    }

    /// Returns a snapshot of current cache occupancy, hit/miss, and eviction counters.
    pub fn stats(&self) -> LottieCacheStats {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats()
    }

    /// Number of completed animations currently retained strongly in the bounded LRU.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lru
            .len()
    }

    /// Returns `true` when the bounded LRU retains no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Estimated CPU bytes currently retained strongly in the bounded LRU.
    pub fn cached_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lru_bytes
    }

    /// Updates the bounded LRU's `max_entries` and `max_bytes` budgets and immediately evicts
    /// least-recently-used entries until within budget.
    pub fn set_budget(&self, max_entries: usize, max_bytes: usize) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.max_entries = max_entries;
        guard.max_bytes = max_bytes;
        guard.evict_to_budget(None);
    }

    /// Evicts a specific cached entry by [`LottieId`], returning `true` if it was present.
    pub fn evict(&self, id: LottieId) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .evict(id)
    }

    /// Clears all weak and LRU cache entries. Active [`Lottie`] handles held by callers stay valid
    /// until dropped.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Drops all unmounted LRU entries (entries held only by this cache with no live caller
    /// [`Lottie`] handle), shrinks the LRU and weak tables, syncs the `rune.image.lottie`
    /// LRU-resident heap gauge, and keeps mounted animations deduplicated in the weak table.
    /// Call from the host's idle rest hook (`App::on_rest`).
    pub fn rest(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rest();
    }

    /// Caps unmounted LRU entries (entries held only by this cache with no live caller [`Lottie`]
    /// handle) to 4 MiB in least-recently-used order, sweeps dead weak entries, and syncs the
    /// `rune.image.lottie` LRU-resident heap gauge while keeping all mounted animations alive
    /// and deduplicated. Call from the host's periodic active trim hook (`App::on_active_trim`).
    pub fn trim_unused(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim_unused();
    }

    /// Loads plain `.json` or `.lottie` (dotLottie v1/v2) bytes off the UI thread, deduplicated by
    /// content hash.
    pub fn load(&self, bytes: impl Into<Arc<[u8]>>) -> Lottie {
        self.load_animation_with_limits(bytes, None, self.config.limits)
    }

    /// Like [`Self::load`], enforcing explicit [`DotLottieLimits`].
    pub fn load_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        limits: DotLottieLimits,
    ) -> Lottie {
        self.load_animation_with_limits(bytes, None, limits)
    }

    /// Loads `.json` or a specific animation id from `.lottie` bytes off the UI thread.
    pub fn load_animation(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
    ) -> Lottie {
        self.load_animation_with_limits(bytes, animation_id, self.config.limits)
    }

    /// Like [`Self::load_animation`], with explicit [`DotLottieLimits`].
    pub fn load_animation_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
        limits: DotLottieLimits,
    ) -> Lottie {
        let bytes = bytes.into();
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-bytes\0");
        hash_opt_str(&mut hash, animation_id);
        hash_dotlottie_limits(&mut hash, &limits);
        hash_limits(&mut hash, self.config.image_limits);
        hash.update(&bytes);
        let id = *hash.finalize().as_bytes();
        self.dispatch(
            id,
            None,
            animation_id.map(str::to_owned),
            limits,
            || LoadInput::Bytes(bytes),
        )
    }

    /// Deduplicates by caller-supplied 32-byte `key` without hashing or converting `bytes` on a
    /// cache hit (mirroring [`ImageCache::load_keyed`]).
    pub fn load_keyed(&self, key: LottieId, bytes: impl Into<Arc<[u8]>>) -> Lottie {
        self.load_keyed_with_limits(key, None, bytes, self.config.limits)
    }

    /// Like [`Self::load_keyed`], selecting `animation_id` within a `.lottie` archive.
    pub fn load_keyed_animation(
        &self,
        key: LottieId,
        animation_id: Option<&str>,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Lottie {
        self.load_keyed_with_limits(key, animation_id, bytes, self.config.limits)
    }

    /// Like [`Self::load_keyed_animation`], with explicit [`DotLottieLimits`].
    pub fn load_keyed_with_limits(
        &self,
        key: LottieId,
        animation_id: Option<&str>,
        bytes: impl Into<Arc<[u8]>>,
        limits: DotLottieLimits,
    ) -> Lottie {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-keyed\0");
        hash.update(&key);
        hash_opt_str(&mut hash, animation_id);
        hash_dotlottie_limits(&mut hash, &limits);
        hash_limits(&mut hash, self.config.image_limits);
        let id = *hash.finalize().as_bytes();
        self.dispatch(
            id,
            None,
            animation_id.map(str::to_owned),
            limits,
            || LoadInput::Bytes(bytes.into()),
        )
    }

    /// Convenience loader for embedded compile-time or app-bundle assets (such as `include_bytes!`)
    /// keyed by a stable string `asset_id`. Cache hits return in O(1) without hashing `bytes`.
    pub fn load_asset(&self, asset_id: &str, bytes: impl Into<Arc<[u8]>>) -> Lottie {
        self.load_asset_animation(asset_id, None, bytes)
    }

    /// Like [`Self::load_asset`], selecting a specific animation id inside a `.lottie` bundle.
    pub fn load_asset_animation(
        &self,
        asset_id: &str,
        animation_id: Option<&str>,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Lottie {
        let key = blake3::hash(asset_id.as_bytes());
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-asset\0");
        hash.update(key.as_bytes());
        hash_opt_str(&mut hash, animation_id);
        hash_dotlottie_limits(&mut hash, &self.config.limits);
        hash_limits(&mut hash, self.config.image_limits);
        let id = *hash.finalize().as_bytes();
        self.dispatch(
            id,
            None,
            animation_id.map(str::to_owned),
            self.config.limits,
            || LoadInput::Bytes(bytes.into()),
        )
    }

    /// Loads `.json` or `.lottie` bytes keyed by `key`, invoking `resolver` on the background
    /// worker to supply bytes for external (`u + p`) image assets and decoding them through
    /// [`ImageCache`].
    pub fn load_with_resolver<F>(
        &self,
        key: LottieId,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
        resolver: F,
    ) -> Lottie
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>> + Send + 'static,
    {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-resolved\0");
        hash.update(&key);
        hash_opt_str(&mut hash, animation_id);
        hash_dotlottie_limits(&mut hash, &self.config.limits);
        hash_limits(&mut hash, self.config.image_limits);
        let id = *hash.finalize().as_bytes();
        self.dispatch(
            id,
            None,
            animation_id.map(str::to_owned),
            self.config.limits,
            || LoadInput::BytesWithResolver(bytes.into(), Box::new(resolver)),
        )
    }

    /// Loads a `.json` or `.lottie` file from disk off the UI thread (native) or fetches a
    /// page-relative URL (web), enforcing regular-file and archive byte-size checks.
    pub fn file(&self, path: impl AsRef<Path>) -> Lottie {
        self.file_animation(path, None)
    }

    /// Like [`Self::file`], selecting `animation_id` within a `.lottie` archive.
    #[inline]
    pub fn file_animation(&self, path: impl AsRef<Path>, animation_id: Option<&str>) -> Lottie {
        self.file_animation_inner(path.as_ref(), animation_id)
    }

    fn file_animation_inner(&self, path: &Path, animation_id: Option<&str>) -> Lottie {
        let path = path.to_path_buf();
        let source = Arc::<str>::from(path.to_string_lossy());
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-file\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash_opt_str(&mut hash, animation_id);
        hash_dotlottie_limits(&mut hash, &self.config.limits);
        hash_limits(&mut hash, self.config.image_limits);
        let id = *hash.finalize().as_bytes();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let url_str = source.to_string();
        self.dispatch(
            id,
            Some(source),
            animation_id.map(str::to_owned),
            self.config.limits,
            move || {
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                {
                    LoadInput::RemoteUrl(url_str)
                }
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                {
                    LoadInput::File(path)
                }
            },
        )
    }

    /// Loads a Lottie animation from `url` using this cache's default [`LottieUrlPolicy`].
    ///
    /// Enforces scheme and SSRF validation before reading any file or issuing any request. On
    /// native, local paths and `file://` URLs load off the UI thread while remote `https://` URLs
    /// require [`Self::load_url_with_fetcher`] or [`Self::load_async`]. When `url` comes from
    /// untrusted remote input, configure or pass [`LottieUrlPolicy::https_only`] so local files and
    /// relative paths are disallowed. On web (`wasm32`), validated URLs fetch via Rune's
    /// size-capped, timeout-guarded browser `fetch` pipeline and abort automatically when all
    /// handles drop.
    pub fn url(&self, url: &str) -> Lottie {
        self.url_with_policy(url, None, &self.config.url_policy)
    }

    /// Like [`Self::url`], selecting `animation_id` inside a `.lottie` archive.
    pub fn url_animation(&self, url: &str, animation_id: Option<&str>) -> Lottie {
        self.url_with_policy(url, animation_id, &self.config.url_policy)
    }

    /// Like [`Self::url_animation`], enforcing an explicit [`LottieUrlPolicy`].
    pub fn url_with_policy(
        &self,
        url: &str,
        animation_id: Option<&str>,
        policy: &LottieUrlPolicy,
    ) -> Lottie {
        let target = match policy.validate(url) {
            Ok(t) => t,
            Err(err) => {
                let id = url_cache_id(url, animation_id, &self.config.limits, self.config.image_limits);
                return immediate_error(id, Some(Arc::from(url)), animation_id, err);
            }
        };
        let source: Arc<str> = match &target {
            LottieUrlTarget::RemoteUrl(canonical) => Arc::from(canonical.as_str()),
            LottieUrlTarget::LocalFile(_) => Arc::from(url),
        };
        let id = url_cache_id(&source, animation_id, &self.config.limits, self.config.image_limits);
        self.dispatch(
            id,
            Some(source),
            animation_id.map(str::to_owned),
            self.config.limits,
            move || match target {
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                LottieUrlTarget::LocalFile(path) => LoadInput::File(path),
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                LottieUrlTarget::LocalFile(_) => LoadInput::RemoteUrl(String::new()),
                LottieUrlTarget::RemoteUrl(valid_url) => LoadInput::RemoteUrl(valid_url),
            },
        )
    }

    /// Validates and canonicalizes `url` against `policy` (blocking disallowed schemes,
    /// credentials, host-encoding tricks, and private/loopback/metadata SSRF hosts before
    /// `fetcher` is ever invoked), then runs `fetcher(canonical_url, max_archive_bytes)` off the
    /// UI thread, re-checks the returned byte length against `max_archive_bytes`, caches the
    /// parsed animation, and wakes the app.
    ///
    /// Pass [`LottieUrlPolicy::https_only`] when `url` comes from untrusted remote input so local
    /// `file://` and relative paths are rejected. On native targets, `fetcher` should disable
    /// automatic HTTP redirects (or re-validate every redirect target) and reject private/loopback
    /// DNS-resolved peer IP addresses before connecting.
    pub fn load_url_with_fetcher<F>(
        &self,
        url: &str,
        animation_id: Option<&str>,
        policy: &LottieUrlPolicy,
        fetcher: F,
    ) -> Lottie
    where
        F: FnOnce(&str, usize) -> Result<Arc<[u8]>, LottieError> + Send + 'static,
    {
        let target = match policy.validate(url) {
            Ok(t) => t,
            Err(err) => {
                let id = url_cache_id(url, animation_id, &self.config.limits, self.config.image_limits);
                return immediate_error(id, Some(Arc::from(url)), animation_id, err);
            }
        };
        let source: Arc<str> = match &target {
            LottieUrlTarget::RemoteUrl(canonical) => Arc::from(canonical.as_str()),
            LottieUrlTarget::LocalFile(_) => Arc::from(url),
        };
        let id = url_cache_id(&source, animation_id, &self.config.limits, self.config.image_limits);
        self.dispatch(
            id,
            Some(source),
            animation_id.map(str::to_owned),
            self.config.limits,
            move || match target {
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                LottieUrlTarget::LocalFile(path) => LoadInput::File(path),
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                LottieUrlTarget::LocalFile(path) => {
                    LoadInput::FetchedUrl(path.to_string_lossy().into_owned(), Box::new(fetcher))
                }
                LottieUrlTarget::RemoteUrl(valid_url) => {
                    LoadInput::FetchedUrl(valid_url, Box::new(fetcher))
                }
            },
        )
    }

    /// Loads `.json` or `.lottie` bytes produced by an arbitrary caller-supplied background
    /// closure (for example an HTTP client, asset pack reader, or async bridge), deduplicated by
    /// `key`. On a cache hit, `loader` is never invoked.
    pub fn load_async<F>(
        &self,
        key: LottieId,
        animation_id: Option<&str>,
        loader: F,
    ) -> Lottie
    where
        F: FnOnce() -> Result<Arc<[u8]>, LottieError> + Send + 'static,
    {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-async\0");
        hash.update(&key);
        hash_opt_str(&mut hash, animation_id);
        hash_dotlottie_limits(&mut hash, &self.config.limits);
        hash_limits(&mut hash, self.config.image_limits);
        let id = *hash.finalize().as_bytes();
        self.dispatch(
            id,
            None,
            animation_id.map(str::to_owned),
            self.config.limits,
            || LoadInput::Loader(Box::new(loader)),
        )
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn load_gated(
        &self,
        key: LottieId,
        bytes: impl Into<Arc<[u8]>>,
        release: std::sync::mpsc::Receiver<()>,
    ) -> Lottie {
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-lottie-gated\0");
        hash.update(&key);
        let id = *hash.finalize().as_bytes();
        self.dispatch(
            id,
            None,
            None,
            self.config.limits,
            || LoadInput::Gated(Box::new(LoadInput::Bytes(bytes.into())), release),
        )
    }

    fn dispatch(
        &self,
        id: LottieId,
        source_url: Option<Arc<str>>,
        animation_id: Option<String>,
        limits: DotLottieLimits,
        make_input: impl FnOnce() -> LoadInput,
    ) -> Lottie {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.lookup_hit(&id) {
                return hit;
            }
        }
        let input = make_input();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.lookup_hit(&id) {
            return hit;
        }
        let state = Arc::new(State::new(
            id,
            source_url,
            animation_id.as_deref().map(Arc::from),
        ));
        let weak = Arc::downgrade(&state);
        guard.insert_weak(id, weak.clone());
        drop(guard);

        let handle = Lottie::new(state);
        let spec = LoadSpec {
            input,
            animation_id,
            limits,
            image_limits: self.config.image_limits,
            images: Arc::clone(&self.images),
        };
        let cache_weak = Arc::downgrade(&self.inner);
        spawn_load(&handle, weak, cache_weak, spec, self.waker.clone());
        handle
    }
}
