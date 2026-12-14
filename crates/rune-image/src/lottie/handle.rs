//! Cheap, cloneable [`Lottie`] handle wrapping an off-UI-thread parsed animation and its decoded
//! embedded/external raster images.

use std::fmt;
use std::sync::{Arc, OnceLock};

use rune_core::{LottieAnimation, LottieControl, LottieError};

use crate::Image;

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

pub(crate) struct LoadedLottie {
    pub(crate) animation: Arc<LottieAnimation>,
    pub(crate) images: Vec<(String, Image)>,
    /// Total LRU eviction budget bytes: parsed animation plus preflighted decoded raster bytes.
    pub(crate) estimated_bytes: usize,
    /// Parsed `LottieAnimation` bytes alone (excluding `ImageCache`-owned raster bytes tracked
    /// under `rune.image.caches`), keeping `rune.image.lottie` strictly disjoint.
    pub(crate) anim_bytes: usize,
}

pub(crate) struct State {
    pub(crate) id: LottieId,
    pub(crate) source_url: Option<Arc<str>>,
    pub(crate) animation_id: Option<Arc<str>>,
    pub(crate) result: OnceLock<Result<Arc<LoadedLottie>, LottieError>>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) notified: OnceLock<()>,
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    pub(crate) fetch_cancel: std::sync::atomic::AtomicU32,
}

impl State {
    pub(crate) fn new(
        id: LottieId,
        source_url: Option<Arc<str>>,
        animation_id: Option<Arc<str>>,
    ) -> Self {
        Self {
            id,
            source_url,
            animation_id,
            result: OnceLock::new(),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            notified: OnceLock::new(),
            #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
            fetch_cancel: std::sync::atomic::AtomicU32::new(0),
        }
    }

    pub(crate) fn set_immediate_error(&self, err: LottieError) {
        self.result.set(Err(err)).ok();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        self.notified.set(()).ok();
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
impl Drop for State {
    fn drop(&mut self) {
        let cancel_id = self
            .fetch_cancel
            .swap(0, std::sync::atomic::Ordering::AcqRel);
        if cancel_id != 0 {
            crate::from_url::cancel_fetch(cancel_id);
        }
    }
}

/// Cheaply cloneable handle to a cached, asynchronously loaded Lottie (`.json` or `.lottie`)
/// animation and any embedded or resolved raster [`Image`] assets.
///
/// While any handle lives, [`LottieCache`](super::LottieCache) deduplicates repeated requests for
/// the same key, content, or URL. Dropping every handle before background work begins cancels the
/// pending load without waking the app.
#[derive(Clone)]
pub struct Lottie(Arc<State>);

impl fmt::Debug for Lottie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lottie")
            .field("id", &self.0.id)
            .field("ready", &self.is_ready())
            .field("source_url", &self.0.source_url)
            .field("animation_id", &self.0.animation_id)
            .finish()
    }
}

impl Lottie {
    pub(crate) fn new(state: Arc<State>) -> Self {
        Self(state)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn state(&self) -> &Arc<State> {
        &self.0
    }

    /// Cache key identifying this Lottie entry.
    #[inline]
    pub fn id(&self) -> LottieId {
        self.0.id
    }

    /// Returns `true` once loading has completed (with either an animation or an error).
    #[inline]
    pub fn is_ready(&self) -> bool {
        self.0.result.get().is_some()
    }

    /// Returns `true` while unpacking, fetching, or parsing is still in flight.
    #[inline]
    pub fn is_pending(&self) -> bool {
        self.0.result.get().is_none()
    }

    /// Current status (`Pending`, `Ready`, or `Error`).
    pub fn status(&self) -> LottieStatus<'_> {
        match self.0.result.get() {
            None => LottieStatus::Pending,
            Some(Ok(loaded)) => LottieStatus::Ready(&loaded.animation),
            Some(Err(err)) => LottieStatus::Error(err),
        }
    }

    /// Parsed [`LottieAnimation`] once ready, or `None` while pending or on error.
    pub fn animation(&self) -> Option<&Arc<LottieAnimation>> {
        self.0.result.get()?.as_ref().ok().map(|l| &l.animation)
    }

    /// Convenience constructor creating a fresh [`LottieControl`] attached to the loaded animation
    /// once ready, or `None` while pending or on error.
    pub fn control(&self) -> Option<LottieControl> {
        self.animation().map(|anim| LottieControl::new(Arc::clone(anim)))
    }

    /// Error diagnostics if loading failed, or `None` while pending or ready.
    pub fn error(&self) -> Option<&LottieError> {
        self.0.result.get()?.as_ref().err()
    }

    /// Embedded, inline, or externally resolved raster image assets decoded through
    /// [`ImageCache`](crate::ImageCache), keyed by Bodymovin asset `id`.
    pub fn images(&self) -> &[(String, Image)] {
        self.0
            .result
            .get()
            .and_then(|r| r.as_ref().ok())
            .map_or(&[], |l| l.images.as_slice())
    }

    /// Looks up a decoded raster [`Image`] asset by Bodymovin asset `id`.
    pub fn image(&self, asset_id: &str) -> Option<&Image> {
        self.images()
            .iter()
            .find(|(id, _)| id == asset_id)
            .map(|(_, img)| img)
    }

    /// Source file path or URL if this handle was loaded from disk or a URL.
    #[inline]
    pub fn source_url(&self) -> Option<&str> {
        self.0.source_url.as_deref()
    }

    /// Explicit animation id selected within a `.lottie` archive, if specified.
    #[inline]
    pub fn animation_id(&self) -> Option<&str> {
        self.0.animation_id.as_deref()
    }

    /// Estimated CPU bytes accounted for this entry in the bounded LRU cache (`0` while pending
    /// or on error).
    pub fn estimated_bytes(&self) -> usize {
        self.0
            .result
            .get()
            .and_then(|r| r.as_ref().ok())
            .map_or(0, |l| l.estimated_bytes)
    }

    /// Blocks until the off-UI-thread load finishes (native) and returns the parsed
    /// [`LottieAnimation`].
    ///
    /// Intended for headless tests and fixture loading; interactive apps should check
    /// [`Self::animation`] and redraw from [`LottieCache`](super::LottieCache)'s `Waker`.
    /// On `wasm32`, returns immediately without blocking (`Err(LottieError::Io(_))` if pending).
    pub fn wait(&self) -> Result<Arc<LottieAnimation>, LottieError> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let res = match self.0.result.get() {
            Some(r) => r,
            None => {
                return Err(LottieError::Io(
                    "Lottie::wait cannot block on web before load finishes; use is_ready and the cache waker".into(),
                ));
            }
        };
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let res = {
            self.0.notified.wait();
            self.0.result.wait()
        };
        match res {
            Ok(loaded) => Ok(Arc::clone(&loaded.animation)),
            Err(err) => Err(err.clone()),
        }
    }
}
