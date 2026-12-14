//! Canonical comparison bits and the environment snapshots behind known-height stamps and parked
//! measurement invalidation.

/// Normalizes an `f32` into canonical comparison bits (`-0.0` -> `0.0`, non-finite -> `u32::MAX`).
#[inline]
pub(crate) fn norm_f32_bits(v: f32) -> u32 {
    if !v.is_finite() {
        u32::MAX
    } else if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}

/// Normalizes an `f64` into canonical comparison bits (`-0.0` -> `0.0`, non-finite -> `u64::MAX`).
#[inline]
pub(crate) fn norm_f64_bits(v: f64) -> u64 {
    if !v.is_finite() {
        u64::MAX
    } else if v == 0.0 {
        0.0f64.to_bits()
    } else {
        v.to_bits()
    }
}

#[inline]
pub(in crate::el::virtual_list) fn normalize_known_height(h: Option<f32>, whole_rows: bool) -> Option<f32> {
    let h = h.filter(|v| v.is_finite())?.max(0.0);
    Some(if whole_rows { (h + 0.5).floor() } else { h })
}

/// Display/layout environment snapshot under which a [`VirtualList`]'s `measured` row heights
/// were laid out. Used to invalidate parked measurements when DPI scale, zoom, OS text scale,
/// languages, icon swap size, text shaping epoch, or cross-axis viewport dimension changed while
/// unmounted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VirtualParkEnv {
    pub scale_bits: u32,
    pub zoom_bits: u32,
    pub text_scale_bits: u32,
    pub languages_gen: u64,
    pub icon_swap: u64,
    pub text_epoch: u64,
    pub viewport_bits: (u32, u32),
}

impl VirtualParkEnv {
    #[inline]
    pub(crate) fn new(
        scale: f32,
        zoom: f32,
        text_scale: f32,
        languages_gen: u64,
        icon_swap: u64,
        text_epoch: u64,
        viewport: (f32, f32),
    ) -> Self {
        Self {
            scale_bits: norm_f32_bits(scale),
            zoom_bits: norm_f32_bits(zoom),
            text_scale_bits: norm_f32_bits(text_scale),
            languages_gen,
            icon_swap,
            text_epoch,
            viewport_bits: (norm_f32_bits(viewport.0), norm_f32_bits(viewport.1)),
        }
    }

    #[inline]
    pub(crate) fn metrics_match(self, other: Self, horizontal: bool) -> bool {
        self.scale_bits == other.scale_bits
            && self.zoom_bits == other.zoom_bits
            && self.text_scale_bits == other.text_scale_bits
            && self.languages_gen == other.languages_gen
            && self.icon_swap == other.icon_swap
            && self.text_epoch == other.text_epoch
            && if horizontal {
                self.viewport_bits.1 == other.viewport_bits.1
            } else {
                self.viewport_bits.0 == other.viewport_bits.0
            }
    }
}

/// Every external input that can affect per-row heights or estimates on a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KnownHeightsKey {
    pub(crate) version: Option<u64>,
    pub(crate) whole_rows: bool,
    pub(crate) scale_bits: u32,
    pub(crate) zoom_bits: u32,
    pub(crate) text_scale_bits: u32,
    pub(crate) languages_gen: u64,
    pub(crate) icon_swap: u64,
    pub(crate) text_epoch: u64,
    pub(crate) bound_bits: (u32, u32, u32),
    pub(crate) committed_cross_bits: Option<u32>,
}
