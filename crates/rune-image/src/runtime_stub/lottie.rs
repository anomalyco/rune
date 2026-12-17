//! Lightweight `LottieCache` and `Lottie` stubs compiled when `runtime` or `lottie` is off.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use rune_core::Waker;
use rune_vector::{DotLottieLimits, LottieAnimation, LottieControl, LottieError, LottieImageAsset};

use crate::{Image, ImageCache, ImageLimits};

#[cfg(not(feature = "runtime"))]
const LOTTIE_DISABLED_MSG: &str = super::RUNTIME_DISABLED_MSG;
#[cfg(feature = "runtime")]
const LOTTIE_DISABLED_MSG: &str = "Lottie loading requires rune-image's `lottie` feature";

const DEFAULT_LOTTIE_CACHE_MAX_ENTRIES: usize = 64;
const DEFAULT_LOTTIE_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_LOTTIE_IMAGE_MAX_SIDE: u32 = 2048;
const DEFAULT_LOTTIE_IMAGE_MAX_ALLOC: u64 = 16 * 1024 * 1024;
const DEFAULT_MAX_LOTTIE_URL_BYTES: usize = 4 * 1024;

fn lottie_disabled_error_ref() -> &'static LottieError {
    static ERR: OnceLock<LottieError> = OnceLock::new();
    ERR.get_or_init(|| LottieError::Io(LOTTIE_DISABLED_MSG.into()))
}

pub type LottieId = [u8; 32];

#[derive(Debug)]
pub enum LottieStatus<'a> {
    Pending,
    Ready(&'a Arc<LottieAnimation>),
    Error(&'a LottieError),
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LottieCacheStats {
    pub live_entries: usize,
    pub lru_entries: usize,
    pub lru_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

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

#[derive(Clone)]
pub struct Lottie {
    _private: (),
}

impl fmt::Debug for Lottie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lottie")
            .field("id", &self.id())
            .field("ready", &self.is_ready())
            .field("source_url", &self.source_url())
            .field("animation_id", &self.animation_id())
            .finish()
    }
}

impl Lottie {
    #[inline]
    fn disabled() -> Self {
        Self { _private: () }
    }

    #[inline]
    pub fn id(&self) -> LottieId {
        [0; 32]
    }

    #[inline]
    pub fn is_ready(&self) -> bool {
        true
    }

    #[inline]
    pub fn is_pending(&self) -> bool {
        false
    }

    #[inline]
    pub fn status(&self) -> LottieStatus<'_> {
        LottieStatus::Error(lottie_disabled_error_ref())
    }

    #[inline]
    pub fn animation(&self) -> Option<&Arc<LottieAnimation>> {
        None
    }

    #[inline]
    pub fn control(&self) -> Option<LottieControl> {
        None
    }

    #[inline]
    pub fn error(&self) -> Option<&LottieError> {
        Some(lottie_disabled_error_ref())
    }

    #[inline]
    pub fn images(&self) -> &[(String, Image)] {
        &[]
    }

    #[inline]
    pub fn image(&self, _asset_id: &str) -> Option<&Image> {
        None
    }

    #[inline]
    pub fn source_url(&self) -> Option<&str> {
        None
    }

    #[inline]
    pub fn animation_id(&self) -> Option<&str> {
        None
    }

    #[inline]
    pub fn estimated_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn wait(&self) -> Result<Arc<LottieAnimation>, LottieError> {
        Err(lottie_disabled_error_ref().clone())
    }
}

pub struct LottieCache {
    images: Arc<ImageCache>,
}

impl LottieCache {
    #[inline]
    pub fn new(waker: Waker) -> Self {
        Self {
            images: Arc::new(ImageCache::new(waker)),
        }
    }

    #[inline]
    pub fn with_config(waker: Waker, _config: LottieCacheConfig) -> Self {
        Self::new(waker)
    }

    #[inline]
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

    #[inline]
    pub fn stats(&self) -> LottieCacheStats {
        LottieCacheStats::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        0
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        true
    }

    #[inline]
    pub fn cached_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn set_budget(&self, _max_entries: usize, _max_bytes: usize) {}

    #[inline]
    pub fn evict(&self, _id: LottieId) -> bool {
        false
    }

    #[inline]
    pub fn clear(&self) {}

    #[inline]
    pub fn rest(&self) {}

    #[inline]
    pub fn trim_unused(&self) {}

    #[inline]
    pub fn load(&self, _bytes: impl Into<Arc<[u8]>>) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_with_limits(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _limits: DotLottieLimits,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_animation(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _animation_id: Option<&str>,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_animation_with_limits(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _animation_id: Option<&str>,
        _limits: DotLottieLimits,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_keyed(&self, _key: LottieId, _bytes: impl Into<Arc<[u8]>>) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_keyed_animation(
        &self,
        _key: LottieId,
        _animation_id: Option<&str>,
        _bytes: impl Into<Arc<[u8]>>,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_keyed_with_limits(
        &self,
        _key: LottieId,
        _animation_id: Option<&str>,
        _bytes: impl Into<Arc<[u8]>>,
        _limits: DotLottieLimits,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_asset(&self, _asset_id: &str, _bytes: impl Into<Arc<[u8]>>) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_asset_animation(
        &self,
        _asset_id: &str,
        _animation_id: Option<&str>,
        _bytes: impl Into<Arc<[u8]>>,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_with_resolver<F>(
        &self,
        _key: LottieId,
        _bytes: impl Into<Arc<[u8]>>,
        _animation_id: Option<&str>,
        _resolver: F,
    ) -> Lottie
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>> + Send + 'static,
    {
        Lottie::disabled()
    }

    #[inline]
    pub fn file(&self, _path: impl AsRef<Path>) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn file_animation(&self, _path: impl AsRef<Path>, _animation_id: Option<&str>) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn url(&self, _url: &str) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn url_animation(&self, _url: &str, _animation_id: Option<&str>) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn url_with_policy(
        &self,
        _url: &str,
        _animation_id: Option<&str>,
        _policy: &LottieUrlPolicy,
    ) -> Lottie {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_url_with_fetcher<F>(
        &self,
        _url: &str,
        _animation_id: Option<&str>,
        _policy: &LottieUrlPolicy,
        _fetcher: F,
    ) -> Lottie
    where
        F: FnOnce(&str, usize) -> Result<Arc<[u8]>, LottieError> + Send + 'static,
    {
        Lottie::disabled()
    }

    #[inline]
    pub fn load_async<F>(&self, _key: LottieId, _animation_id: Option<&str>, _loader: F) -> Lottie
    where
        F: FnOnce() -> Result<Arc<[u8]>, LottieError> + Send + 'static,
    {
        Lottie::disabled()
    }
}
