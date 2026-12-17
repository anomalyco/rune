//! [`LottieCache`] loaders for bytes, caller keys, bundled assets, external-image resolvers,
//! files, URLs, fetchers, and async closures, each hashed into a [`LottieId`] for `dispatch`.

use std::path::Path;
use std::sync::Arc;

use rune_vector::{DotLottieLimits, LottieError, LottieImageAsset};

use crate::decode::hash_limits;

use super::super::handle::{Lottie, LottieId};
use super::super::key::{hash_dotlottie_limits, hash_opt_str, immediate_error, url_cache_id};
use super::super::url::{LottieUrlPolicy, LottieUrlTarget};
use super::super::worker::LoadInput;
use super::LottieCache;

impl LottieCache {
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
    #[inline]
    pub fn load_animation_with_limits(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        animation_id: Option<&str>,
        limits: DotLottieLimits,
    ) -> Lottie {
        self.load_animation_bytes(bytes.into(), animation_id, limits)
    }

    fn load_animation_bytes(
        &self,
        bytes: Arc<[u8]>,
        animation_id: Option<&str>,
        limits: DotLottieLimits,
    ) -> Lottie {
        let mut hash = rune_core::blake3::Hasher::new();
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
    /// cache hit (mirroring [`ImageCache::load_keyed`](crate::ImageCache::load_keyed)).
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
        let mut hash = rune_core::blake3::Hasher::new();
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
        let key = rune_core::blake3::hash(asset_id.as_bytes());
        let mut hash = rune_core::blake3::Hasher::new();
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
    /// [`ImageCache`](crate::ImageCache).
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
        let mut hash = rune_core::blake3::Hasher::new();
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
        let mut hash = rune_core::blake3::Hasher::new();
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
        let mut hash = rune_core::blake3::Hasher::new();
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
        let mut hash = rune_core::blake3::Hasher::new();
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
}
