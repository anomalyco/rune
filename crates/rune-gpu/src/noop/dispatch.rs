//! Zero-heap-vtable 2-variant `Native | Noop` dispatch wrapper active only when
//! `cfg(feature = "test-gpu-noop")` pairs a native direct backend with the headless [`super`]
//! backend.
//!
//! Non-`test-gpu-noop` builds compile straight to single concrete backend types with zero runtime
//! tag branching; `wasm32-wasip2` (`cfg(direct_noop)`) compiles straight to concrete `Noop*` types.

use crate::types::{Backends, InstanceDescriptor};

/// 2-variant zero-heap-vtable dispatch enum pairing a platform direct backend handle `N` with a
/// pure-Rust [`super`] headless mock handle `M`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NativeOrNoop<N, M> {
    Native(N),
    Noop(M),
}

impl<N, M> NativeOrNoop<N, M> {
    /// Returns `true` when this handle routes to the native hardware backend.
    #[inline]
    #[must_use]
    pub const fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }

    /// Returns `true` when this handle routes to the pure-Rust `noop` backend.
    #[inline]
    #[must_use]
    pub const fn is_noop(&self) -> bool {
        matches!(self, Self::Noop(_))
    }

    /// Borrows the native variant when active.
    #[inline]
    #[must_use]
    pub const fn as_native(&self) -> Option<&N> {
        match self {
            Self::Native(v) => Some(v),
            Self::Noop(_) => None,
        }
    }

    /// Borrows the noop variant when active.
    #[inline]
    #[must_use]
    pub const fn as_noop(&self) -> Option<&M> {
        match self {
            Self::Native(_) => None,
            Self::Noop(v) => Some(v),
        }
    }

    /// Maps either branch without heap allocation or trait-object erasure.
    #[inline]
    pub fn map_both<RN, RM>(
        self,
        f_native: impl FnOnce(N) -> RN,
        f_noop: impl FnOnce(M) -> RM,
    ) -> NativeOrNoop<RN, RM> {
        match self {
            Self::Native(v) => NativeOrNoop::Native(f_native(v)),
            Self::Noop(v) => NativeOrNoop::Noop(f_noop(v)),
        }
    }
}

/// Decides whether an [`InstanceDescriptor`] should construct the `Noop` variant under
/// `test-gpu-noop`.
#[inline]
#[must_use]
pub fn selects_noop(desc: &InstanceDescriptor) -> bool {
    desc.backend_options.noop.enable && desc.backends.contains(Backends::NOOP)
}