#![forbid(unsafe_code)]
//! Fallback `LottieCache` / `Lottie` API stub compiled when `feature = "json"` is disabled.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use rune_core::{
    DotLottieLimits, LottieAnimation, LottieControl, LottieError, LottieImageAsset, Waker,
};

use crate::{Image, ImageCache, ImageLimits};

// Keep `mips::mip_chain_bytes` live when `lottie/worker.rs` is gated out without editing `mips.rs`.
const _: fn(u32, u32) -> usize = crate::mips::mip_chain_bytes;

const DEFAULT_LOTTIE_CACHE_MAX_ENTRIES: usize = 64;
const DEFAULT_LOTTIE_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_LOTTIE_IMAGE_MAX_SIDE: u32 = 2048;
const DEFAULT_LOTTIE_IMAGE_MAX_ALLOC: u64 = 16 * 1024 * 1024;
const DEFAULT_MAX_LOTTIE_URL_BYTES: usize = 4 * 1024;

/// Content-addressed or key-derived 32-byte identifier for a cached [`Lottie`] load.
pub type LottieId = [u8; 32];

/// Current resolution state of a [`Lottie`] handle.
#[derive(Debug)]
pub enum LottieStatus<'a> {
    /// Still unpacking, parsing, or fetching off the UI thread.
    Pending,
    /// Parsed and ready to sample or drive via [`LottieControl`].
    Ready(&'a Arc<LottieAnimation>),
    /// Loading or validation failed.
    Error(&'a LottieError),
}

/// URL validation policy for [`LottieCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LottieUrlPolicy {
    pub allow_file: bool,
    pub allow_http: bool,
    pub allow_private_hosts: bool,
    pub allow_relative: bool,
    pub max_url_bytes: usize,
    pub allowed_hosts: Vec<String>,
}

impl Default for LottieUrlPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl LottieUrlPolicy {
    #[must_use]
    pub fn strict() -> Self {
        Self {
            allow_file: !cfg!(all(target_arch = "wasm32", target_os = "unknown")),
            allow_http: false,
            allow_private_hosts: false,
            allow_relative: true,
            max_url_bytes: DEFAULT_MAX_LOTTIE_URL_BYTES,
            allowed_hosts: Vec::new(),
        }
    }

    #[must_use]
    pub fn https_only() -> Self {
        Self {
            allow_file: false,
            allow_http: false,
            allow_private_hosts: false,
            allow_relative: false,
            max_url_bytes: DEFAULT_MAX_LOTTIE_URL_BYTES,
            allowed_hosts: Vec::new(),
        }
    }

    #[must_use]
    pub fn allow_local_dev() -> Self {
        Self {
            allow_http: true,
            allow_private_hosts: true,
            ..Self::strict()
        }
    }

    #[must_use]
    pub const fn with_allow_http(mut self, allow: bool) -> Self {
        self.allow_http = allow;
        self
    }

    #[must_use]
    pub const fn with_allow_file(mut self, allow: bool) -> Self {
        self.allow_file = allow;
        self
    }

    #[must_use]
    pub const fn with_allow_private_hosts(mut self, allow: bool) -> Self {
        self.allow_private_hosts = allow;
        self
    }

    #[must_use]
    pub const fn with_allow_relative(mut self, allow: bool) -> Self {
        self.allow_relative = allow;
        self
    }

    #[must_use]
    pub const fn with_max_url_bytes(mut self, max_bytes: usize) -> Self {
        self.max_url_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_allowed_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.allowed_hosts = hosts
            .into_iter()
            .map(|h| h.as_ref().trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        self
    }
}

/// Configuration for [`LottieCache`].
#[derive(Clone, Debug, PartialEq)]
pub struct LottieCacheConfig {
    pub max_entries: usize,
    pub max_bytes: usize,
    pub limits: DotLottieLimits,
    pub image_limits: ImageLimits,
    pub url_policy: LottieUrlPolicy,
}

impl Default for LottieCacheConfig {
    fn default() -> Self {
        let max_px =
            u64::from(DEFAULT_LOTTIE_IMAGE_MAX_SIDE) * u64::from(DEFAULT_LOTTIE_IMAGE_MAX_SIDE);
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

/// Runtime statistics for [`LottieCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LottieCacheStats {
    pub live_entries: usize,
    pub lru_entries: usize,
    pub lru_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

struct StubLottieState {
    id: LottieId,
    source_url: Option<Arc<str>>,
    animation_id: Option<Arc<str>>,
    error: LottieError,
}

/// Cheaply cloneable handle to a cached, asynchronously loaded Lottie animation.
#[derive(Clone)]
pub struct Lottie(Arc<StubLottieState>);

impl fmt::Debug for Lottie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lottie")
            .field("id", &self.0.id)
            .field("ready", &true)
            .field("source_url", &self.0.source_url)
            .field("animation_id", &self.0.animation_id)
            .finish()
    }
}

impl Lottie {
    #[cold]
    #[inline(never)]
    fn disabled(id: LottieId, source_url: Option<Arc<str>>, animation_id: Option<&str>) -> Self {
        Self(Arc::new(StubLottieState {
            id,
            source_url,
            animation_id: animation_id.map(Arc::from),
            error: LottieError::InvalidJson(
                "Lottie JSON parsing requires the `json` feature".into(),
            ),
        }))
    }

    #[inline]
    pub fn id(&self) -> LottieId {
        self.0.id
    }

    #[inline]
    pub fn is_ready(&self) -> bool {
        true
    }

    #[inline]
    pub fn is_pending(&self) -> bool {
        false
    }

    pub fn status(&self) -> LottieStatus<'_> {
        LottieStatus::Error(&self.0.error)
    }

    pub fn animation(&self) -> Option<&Arc<LottieAnimation>> {
        None
    }

    pub fn control(&self) -> Option<LottieControl> {
        None
    }

    pub fn error(&self) -> Option<&LottieError> {
        Some(&self.0.error)
    }

    pub fn images(&self) -> &[(String, Image)] {
        &[]
    }

    pub fn image(&self, _asset_id: &str) -> Option<&Image> {
        None
    }

    #[inline]
    pub fn source_url(&self) -> Option<&str> {
        self.0.source_url.as_deref()
    }

    #[inline]
    pub fn animation_id(&self) -> Option<&str> {
        self.0.animation_id.as_deref()
    }

    pub fn estimated_bytes(&self) -> usize {
        0
    }

    pub fn wait(&self) -> Result<Arc<LottieAnimation>, LottieError> {
        Err(self.0.error.clone())
    }
}

/// Cached, off-UI-thread loader for Lottie and dotLottie animations.
pub struct LottieCache {
    images: Arc<ImageCache>,
}

impl LottieCache {
    pub fn new(waker: Waker) -> Self {
        Self::with_config(waker, LottieCacheConfig::default())
    }

    pub fn with_config(waker: Waker, config: LottieCacheConfig) -> Self {
        let images = Arc::new(ImageCache::new(waker.clone()));
        Self::with_image_cache(waker, images, config)
    }

    pub fn with_image_cache(
        _waker: Waker,
        images: Arc<ImageCache>,
        _config: LottieCacheConfig,
    ) -> Self {
        Self { images }
    }

    #[inline]
    pub fn image_cache(&self) -> &Arc<ImageCache> {
        &self.images
    }

    pub fn stats(&self) -> LottieCacheStats {
        LottieCacheStats::default()
    }

    pub fn len(&self) -> usize {
        0
    }

    pub fn is_empty(&self) -> bool {
        true
    }

    pub fn cached_bytes(&self) -> usize {
        0
    }

    pub fn set_budget(&self, _max_entries: usize, _max_bytes: usize) {}

    pub fn evict(&self, _id: LottieId) -> bool {
        false
    }

    pub fn clear(&self) {}

    pub fn rest(&self) {}

    pub fn trim_unused(&self) {}

    pub fn load(&self, bytes: impl Into<Arc<[u8]>>) -> Lottie {
        self.load_animation(bytes, None)
    }

    pub fn load_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        _limits: DotLottieLimits,
    ) -> Lottie {
        self.load_animation(bytes, None)
    }

    pub fn load_animation(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
    ) -> Lottie {
        let _ = bytes.into();
        Lottie::disabled([0; 32], None, animation_id)
    }

    pub fn load_animation_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
        _limits: DotLottieLimits,
    ) -> Lottie {
        self.load_animation(bytes, animation_id)
    }

    pub fn load_keyed(&self, key: LottieId, bytes: impl Into<Arc<[u8]>>) -> Lottie {
        self.load_keyed_animation(key, None, bytes)
    }

    pub fn load_keyed_animation(
        &self,
        key: LottieId,
        animation_id: Option<&str>,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Lottie {
        let _ = bytes.into();
        Lottie::disabled(key, None, animation_id)
    }

    pub fn load_keyed_with_limits(
        &self,
        key: LottieId,
        animation_id: Option<&str>,
        bytes: impl Into<Arc<[u8]>>,
        _limits: DotLottieLimits,
    ) -> Lottie {
        self.load_keyed_animation(key, animation_id, bytes)
    }

    pub fn load_asset(&self, asset_id: &str, bytes: impl Into<Arc<[u8]>>) -> Lottie {
        self.load_asset_animation(asset_id, None, bytes)
    }

    pub fn load_asset_animation(
        &self,
        _asset_id: &str,
        animation_id: Option<&str>,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Lottie {
        let _ = bytes.into();
        Lottie::disabled([0; 32], None, animation_id)
    }

    pub fn load_with_resolver<F>(
        &self,
        key: LottieId,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
        _resolver: F,
    ) -> Lottie
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>> + Send + 'static,
    {
        let _ = bytes.into();
        Lottie::disabled(key, None, animation_id)
    }

    pub fn file(&self, path: impl AsRef<Path>) -> Lottie {
        self.file_animation(path, None)
    }

    pub fn file_animation(&self, path: impl AsRef<Path>, animation_id: Option<&str>) -> Lottie {
        let _ = path.as_ref();
        Lottie::disabled([0; 32], None, animation_id)
    }

    pub fn url(&self, url: &str) -> Lottie {
        self.url_animation(url, None)
    }

    pub fn url_animation(&self, url: &str, animation_id: Option<&str>) -> Lottie {
        Lottie::disabled([0; 32], Some(Arc::from(url)), animation_id)
    }

    pub fn url_with_policy(
        &self,
        url: &str,
        animation_id: Option<&str>,
        _policy: &LottieUrlPolicy,
    ) -> Lottie {
        Lottie::disabled([0; 32], Some(Arc::from(url)), animation_id)
    }

    pub fn load_url_with_fetcher<F>(
        &self,
        url: &str,
        animation_id: Option<&str>,
        _policy: &LottieUrlPolicy,
        _fetcher: F,
    ) -> Lottie
    where
        F: FnOnce(&str, usize) -> Result<Arc<[u8]>, LottieError> + Send + 'static,
    {
        Lottie::disabled([0; 32], Some(Arc::from(url)), animation_id)
    }

    pub fn load_async<F>(&self, key: LottieId, animation_id: Option<&str>, _loader: F) -> Lottie
    where
        F: FnOnce() -> Result<Arc<[u8]>, LottieError> + Send + 'static,
    {
        Lottie::disabled(key, None, animation_id)
    }
}
