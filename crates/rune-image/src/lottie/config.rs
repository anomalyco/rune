//! Configuration and statistics types for [`LottieCache`](super::LottieCache).

use rune_vector::DotLottieLimits;

use crate::ImageLimits;

use super::url::LottieUrlPolicy;

/// Default maximum completed animations retained strongly in [`LottieCache`](super::LottieCache)'s
/// bounded LRU.
const DEFAULT_LOTTIE_CACHE_MAX_ENTRIES: usize = 64;
/// Default maximum estimated CPU memory retained strongly in [`LottieCache`](super::LottieCache)'s
/// bounded LRU (`32 MiB`).
const DEFAULT_LOTTIE_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Default per-asset raster side cap for Lottie image decoding (`2048 px`).
const DEFAULT_LOTTIE_IMAGE_MAX_SIDE: u32 = 2048;
/// Default per-asset decoded RGBA8 buffer cap for Lottie image decoding (`16 MiB`).
const DEFAULT_LOTTIE_IMAGE_MAX_ALLOC: u64 = 16 * 1024 * 1024;

/// Configuration for [`LottieCache`](super::LottieCache): bounded LRU budgets, parse/archive
/// limits, embedded image decode limits, and URL security policy.
#[derive(Clone, Debug, PartialEq)]
pub struct LottieCacheConfig {
    /// Maximum number of completed animations retained strongly by the bounded LRU cache
    /// (default `64`). Set to `0` for weak-only deduplication without LRU retention.
    pub max_entries: usize,
    /// Maximum total estimated CPU bytes retained strongly by the bounded LRU cache
    /// (default `32 MiB`). Items larger than `max_bytes` still load and share via weak handles
    /// while held, without evicting smaller LRU entries.
    pub max_bytes: usize,
    /// Default parse and `.lottie` ZIP archive resource limits.
    pub limits: DotLottieLimits,
    /// Per-image raster decode limits applied to embedded, inline, and resolved image assets.
    pub image_limits: ImageLimits,
    /// Default URL scheme and SSRF policy applied by [`LottieCache::url`](super::LottieCache::url).
    pub url_policy: LottieUrlPolicy,
}

impl Default for LottieCacheConfig {
    fn default() -> Self {
        let max_px = u64::from(DEFAULT_LOTTIE_IMAGE_MAX_SIDE)
            * u64::from(DEFAULT_LOTTIE_IMAGE_MAX_SIDE);
        Self {
            max_entries: DEFAULT_LOTTIE_CACHE_MAX_ENTRIES,
            max_bytes: DEFAULT_LOTTIE_CACHE_MAX_BYTES,
            limits: DotLottieLimits::default(),
            image_limits: ImageLimits::new()
                .with_max_side(DEFAULT_LOTTIE_IMAGE_MAX_SIDE)
                .with_max_pixels(max_px)
                .with_max_alloc(DEFAULT_LOTTIE_IMAGE_MAX_ALLOC),
            url_policy: LottieUrlPolicy::strict(),
        }
    }
}

/// Snapshot of [`LottieCache`](super::LottieCache) occupancy and hit/miss/eviction counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LottieCacheStats {
    /// Active entries currently tracked in the weak deduplication table (including LRU entries).
    pub live_entries: usize,
    /// Completed entries currently retained strongly in the bounded LRU.
    pub lru_entries: usize,
    /// Total estimated CPU bytes currently retained strongly in the bounded LRU.
    pub lru_bytes: usize,
    /// Cumulative cache hits served without re-parsing.
    pub hits: u64,
    /// Cumulative cache misses dispatched for loading.
    pub misses: u64,
    /// Cumulative LRU evictions triggered by budget limits, `trim_unused`, or `rest`.
    pub evictions: u64,
}
