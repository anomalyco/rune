//! Public [`Runtime<S>`] forwarders for descriptor-based font registration and per-family size
//! adjustments.

use super::*;

impl<S: 'static> Runtime<S> {
    /// Registers font bytes with a [`FontFace`](crate::text::FontFace) descriptor (such as CSS
    /// `@font-face { unicode-range }`) into the process-wide font collection at runtime, matching
    /// [`Tx::add_font_with`](crate::Tx::add_font_with).
    #[inline(always)]
    pub fn add_font_with(
        &mut self,
        bytes: impl Into<std::sync::Arc<[u8]>>,
        face: crate::text::FontFace,
    ) -> Vec<String> {
        self.core_mut().add_font_with(bytes, face)
    }

    /// Zero-copy static-slice counterpart of [`Self::add_font_with`], matching
    /// [`Tx::add_static_font_with`](crate::Tx::add_static_font_with).
    #[inline(always)]
    pub fn add_static_font_with(
        &mut self,
        bytes: &'static [u8],
        face: crate::text::FontFace,
    ) -> Vec<String> {
        self.core_mut().add_static_font_with(bytes, face)
    }

    /// Sets (or clears when `factor` is `1.0`, non-positive, or non-finite) the per-family size
    /// adjustment multiplier (CSS `@font-face { size-adjust }`) for `family` across every runtime
    /// on this thread, matching [`Tx::set_family_size_adjust`](crate::Tx::set_family_size_adjust).
    #[inline(always)]
    pub fn set_family_size_adjust(&mut self, family: impl AsRef<str>, factor: f32) {
        self.core_mut().set_family_size_adjust(family, factor);
    }

    /// Clears any per-family size adjustment registered for `family` across every runtime on this
    /// thread, matching [`Tx::clear_family_size_adjust`](crate::Tx::clear_family_size_adjust).
    #[inline(always)]
    pub fn clear_family_size_adjust(&mut self, family: impl AsRef<str>) {
        self.core_mut().clear_family_size_adjust(family);
    }

    /// Registered size adjustment multiplier for `family` on this runtime, or `None` when
    /// unadjusted (`1.0`).
    #[inline(always)]
    pub fn family_size_adjust(&self, family: impl AsRef<str>) -> Option<f32> {
        self.core().family_size_adjust(family)
    }
}
