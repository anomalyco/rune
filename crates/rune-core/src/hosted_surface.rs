//! Type-erased native-surface handle shared between `rune-core`, `rune-media`, and element
//! layers without pulling `rune-media` into element types.

#![forbid(unsafe_code)]

use std::any::Any;
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Stable, process-unique monotonic identifier for a `NativeSurface`.
///
/// Unlike raw pointer addresses, a [`NativeSurfaceId`] is never reused after a surface drops, and
/// all clones of the same surface share the same identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeSurfaceId(NonZeroU64);

impl NativeSurfaceId {
    /// Allocates the next monotonic non-zero [`NativeSurfaceId`].
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self::next_from(&NEXT)
    }

    #[inline]
    fn next_from(counter: &AtomicU64) -> Self {
        let id = counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                if cur < u64::MAX { Some(cur + 1) } else { None }
            })
            .expect("native surface id counter exhausted");
        Self(NonZeroU64::new(id).expect("native surface id counter exhausted"))
    }

    /// Wraps a raw non-zero numeric identifier.
    #[inline]
    #[must_use]
    pub const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    /// Returns the raw non-zero numeric identifier.
    #[inline]
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for NativeSurfaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One `NativeSurface` and producer `frame_id` actually sampled while encoding a `Drawn` frame.
///
/// Join with `FramePresented` via the enclosing `FrameEncoded`'s `window` and `seq` to correlate
/// producer-supplied frame identifiers with display presentation feedback without racing
/// subsequent pushes or enabling per-frame GPU timestamp queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SampledSurfaceFrame {
    /// Stable, monotonic identifier of the sampled native surface (`NativeSurface::id`).
    pub surface_id: NativeSurfaceId,
    /// Producer-supplied `frame_id` from the push call that published the sampled frame.
    pub frame_id: u64,
}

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
    fn assert_id<
        T: Copy + Clone + fmt::Debug + Eq + Ord + std::hash::Hash + Send + Sync + 'static,
    >() {
    }
    fn assert_sample<
        T: Copy + Clone + fmt::Debug + Eq + std::hash::Hash + Send + Sync + 'static,
    >() {
    }
    assert_send_sync::<HostedSurface>();
    assert_id::<NativeSurfaceId>();
    assert_sample::<SampledSurfaceFrame>();
};

const _: () = {
    assert!(std::mem::size_of::<NativeSurfaceId>() == 8);
    assert!(std::mem::size_of::<Option<NativeSurfaceId>>() == 8);
    assert!(std::mem::size_of::<SampledSurfaceFrame>() == 16);
};

#[cfg(test)]
mod tests {
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_surface_id_exhaustion_panics_without_wrapping_or_reusing() {
        use super::{AtomicU64, NativeSurfaceId, Ordering};
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(NativeSurfaceId::next_from(&counter).get(), u64::MAX - 1);
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);

        for _ in 0..2 {
            let panicked = catch_unwind(AssertUnwindSafe(|| NativeSurfaceId::next_from(&counter)));
            assert!(panicked.is_err(), "u64::MAX exhaustion must panic");
            assert_eq!(
                counter.load(Ordering::Relaxed),
                u64::MAX,
                "exhausted counter must not be modified or wrap to 0/1"
            );
        }
    }
}
