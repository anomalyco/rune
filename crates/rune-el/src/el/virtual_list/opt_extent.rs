//! 4-byte NaN-boxed optional row extent for [`super::VirtualList`].

#![forbid(unsafe_code)]

use std::fmt;

/// 4-byte NaN-boxed `Option<f32>` for per-row extents (`measured`, `known`, `estimates`).
///
/// `f32::NAN` encodes `None`; any finite `f32` value encodes `Some(v)`. Non-finite `Some` inputs
/// (`NaN`, `±Inf`) map cleanly to [`Self::NONE`] to uphold `VirtualList`'s finite extent contract.
#[derive(Clone, Copy)]
#[repr(transparent)]
#[doc(hidden)] pub struct OptExtent(f32);

const _: () = assert!(size_of::<OptExtent>() == 4);

impl OptExtent {
    /// Sentinel encoding `None`.
    #[doc(hidden)] pub const NONE: Self = Self(f32::NAN);

    /// Packs `Option<f32>` into 4 bytes; `None` and non-finite `Some` values map to [`Self::NONE`].
    #[inline]
    #[doc(hidden)] pub const fn from_option(opt: Option<f32>) -> Self {
        match opt {
            Some(v) if v.is_finite() => Self(v),
            _ => Self::NONE,
        }
    }

    /// Returns `true` when an extent is present (not `NaN`).
    #[inline]
    #[doc(hidden)] pub const fn is_some(self) -> bool {
        !self.0.is_nan()
    }

    /// Returns `true` when no extent is stored (`NaN`).
    #[inline]
    #[doc(hidden)] pub const fn is_none(self) -> bool {
        self.0.is_nan()
    }

    /// Unpacks back to `Option<f32>`.
    #[inline]
    #[doc(hidden)] pub const fn to_option(self) -> Option<f32> {
        if self.0.is_nan() {
            None
        } else {
            Some(self.0)
        }
    }
}

impl Default for OptExtent {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

impl PartialEq for OptExtent {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.to_option() == other.to_option()
    }
}

impl From<Option<f32>> for OptExtent {
    #[inline]
    fn from(opt: Option<f32>) -> Self {
        Self::from_option(opt)
    }
}

impl From<OptExtent> for Option<f32> {
    #[inline]
    fn from(ext: OptExtent) -> Self {
        ext.to_option()
    }
}

impl fmt::Debug for OptExtent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_option(), f)
    }
}
