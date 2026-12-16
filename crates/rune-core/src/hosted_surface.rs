//! Type-erased native-surface handle shared between `rune-core`, `rune-media`, and element
//! layers without pulling `rune-media` into element types.

#![forbid(unsafe_code)]

use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// Type-erased, cheaply cloned handle to a hosted native surface (such as
/// `rune_media::NativeSurface`), preserving `Send + Sync` bounds and the underlying surface's
/// stable identity key without exposing `rune-media` types.
#[derive(Clone)]
pub struct HostedSurface {
    inner: Arc<dyn Any + Send + Sync>,
    key: usize,
}

impl HostedSurface {
    /// Wraps a concrete surface handle together with its stable identity `key` (for example
    /// `NativeSurface::key()`).
    #[inline]
    pub fn new<T: Any + Send + Sync + 'static>(surface: T, key: usize) -> Self {
        Self {
            inner: Arc::new(surface),
            key,
        }
    }

    /// Wraps an existing type-erased `Arc` together with its stable identity `key`.
    #[inline]
    pub fn from_arc(inner: Arc<dyn Any + Send + Sync>, key: usize) -> Self {
        Self { inner, key }
    }

    /// Stable identity key of the underlying surface, matching across clones of the same
    /// concrete surface even when wrapped separately.
    #[inline]
    #[must_use]
    pub const fn key(&self) -> usize {
        self.key
    }

    /// Borrows the underlying concrete surface if it has type `T`.
    #[inline]
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.inner.downcast_ref::<T>()
    }

    /// Borrows the underlying type-erased payload.
    #[inline]
    pub fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self.inner.as_ref()
    }

    /// Returns `true` when both handles share the same underlying `Arc` allocation.
    #[inline]
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl fmt::Debug for HostedSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("HostedSurface").field(&self.key).finish()
    }
}

/// Conversion from a concrete native surface handle (such as `rune_media::NativeSurface`) into
/// an opaque [`HostedSurface`] accepted by `El::native_surface`.
pub trait AsHostedSurface {
    /// Returns an opaque, cheaply cloned [`HostedSurface`] referencing this surface.
    fn to_hosted_surface(&self) -> HostedSurface;
}

impl AsHostedSurface for HostedSurface {
    #[inline]
    fn to_hosted_surface(&self) -> HostedSurface {
        self.clone()
    }
}

/// Conversion from a concrete video player handle (such as `rune_media::Player`) into the opaque
/// [`HostedSurface`] of its underlying video surface, accepted by `El::video`.
pub trait AsHostedVideo {
    /// Returns an opaque, cheaply cloned [`HostedSurface`] for this player's video output.
    fn to_hosted_video_surface(&self) -> HostedSurface;
}

const _: fn() = || {
    fn assert_send_sync<T: Clone + fmt::Debug + Send + Sync + 'static>() {}
    assert_send_sync::<HostedSurface>();
};
