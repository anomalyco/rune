//! Cache key encoding and axis-masking for [`CompactCache`](super::CompactCache).

use crate::geom::{AvailableSpace, Size};
use crate::types::{LayoutInput, RequestedAxis, SizingMode};

const INFINITY_BITS: u32 = f32::INFINITY.to_bits();
const NEG_INFINITY_BITS: u32 = f32::NEG_INFINITY.to_bits();

const SIGN_BIT_1: u64 = 1u64 << 63;
const SIGN_BIT_2: u64 = 1u64 << 31;
const BOTH_SIGN_BITS_MASK: u64 = SIGN_BIT_1 | SIGN_BIT_2;
const NON_SIGN_BITS_MASK: u64 = !BOTH_SIGN_BITS_MASK;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn normalize_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn option_cache_key(input: Option<f32>) -> u32 {
    match input {
        Some(value) => normalize_zero(value).to_bits(),
        None => INFINITY_BITS,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn size_option_cache_key(input: Size<Option<f32>>) -> u64 {
    ((option_cache_key(input.width) as u64) << 32) | (option_cache_key(input.height) as u64)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn available_space_cache_key(input: AvailableSpace) -> u32 {
    match input {
        // Normalize before negating so `Definite(±0.0)` both encode as `-0.0` (`0x8000_0000`),
        // staying disjoint from `Some(±0.0)` (`0x0000_0000`) and `±INFINITY_BITS`.
        AvailableSpace::Definite(value) => (-normalize_zero(value)).to_bits(),
        AvailableSpace::MinContent => NEG_INFINITY_BITS,
        AvailableSpace::MaxContent => INFINITY_BITS,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn mixed_cache_key(kd: Option<f32>, avs: AvailableSpace) -> u32 {
    match kd {
        Some(value) => normalize_zero(value).to_bits(),
        None => available_space_cache_key(avs),
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
const fn axis_cache_slot(kd: Option<f32>, avs: AvailableSpace) -> usize {
    if kd.is_some() {
        0
    } else {
        match avs {
            AvailableSpace::Definite(_) => 1,
            AvailableSpace::MaxContent => 2,
            AvailableSpace::MinContent => 3,
        }
    }
}

/// Maps a `RunMode::ComputeSize` probe's `(known_dimensions, available_space)` into one of 16
/// exhaustive, mutually disjoint direct-mapped buckets (`0..16`), mirroring `mixed_cache_key`'s
/// 4 per-axis probe classes (`Some(_)`, `Definite(_)`, `MaxContent`, `MinContent`) across
/// `(width << 2) | height`.
///
/// Keeping all 4×4 classes disjoint ensures repeated single-bucket resize probes overwrite in
/// place without evicting intrinsic probes, and prevents `(MinContent, MaxContent)` vs
/// `(MinContent, MinContent)` (and `Definite` vs `MaxContent`/`MinContent`) from aliasing and
/// thrashing to `O(N²)` on deeply nested alternating `Row`/`Column` flex trees.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn compute_cache_slot(kd: Size<Option<f32>>, avs: Size<AvailableSpace>) -> usize {
    (axis_cache_slot(kd.width, avs.width) << 2) | axis_cache_slot(kd.height, avs.height)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn size_mixed_cache_key(kd: Size<Option<f32>>, avs: Size<AvailableSpace>) -> u64 {
    ((mixed_cache_key(kd.width, avs.width) as u64) << 32)
        | (mixed_cache_key(kd.height, avs.height) as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CacheKey {
    pub(super) kd_available_space: u64,
    pub(super) parent_size: u64,
    pub(super) kd_def: u8,
}

impl CacheKey {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn from_input_masked(
        input: &LayoutInput,
        ignore_parent_w: bool,
        ignore_parent_h: bool,
    ) -> Self {
        let extra_bits = match input.axis {
            RequestedAxis::Horizontal => SIGN_BIT_1,
            RequestedAxis::Vertical => SIGN_BIT_2,
            RequestedAxis::Both => SIGN_BIT_1 | SIGN_BIT_2,
        };
        let def_w =
            input.known_dimensions_are_definite.width || input.known_dimensions.width.is_none();
        let def_h =
            input.known_dimensions_are_definite.height || input.known_dimensions.height.is_none();
        let parent_size = Size {
            width: if ignore_parent_w { None } else { input.parent_size.width },
            height: if ignore_parent_h { None } else { input.parent_size.height },
        };
        Self {
            kd_available_space: size_mixed_cache_key(input.known_dimensions, input.available_space),
            parent_size: (size_option_cache_key(parent_size) & NON_SIGN_BITS_MASK) | extra_bits,
            kd_def: (def_w as u8) | ((def_h as u8) << 1),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn parent_size_values(parent_size: u64) -> u64 {
        parent_size & NON_SIGN_BITS_MASK
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn requested_axis_bits(parent_size: u64) -> u64 {
        parent_size & BOTH_SIGN_BITS_MASK
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn size_is_valid_for(entry_parent_size: u64, query_parent_size: u64) -> bool {
        let entry_axis = Self::requested_axis_bits(entry_parent_size);
        entry_axis == BOTH_SIGN_BITS_MASK
            || entry_axis == Self::requested_axis_bits(query_parent_size)
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn cache_mode(input: &LayoutInput) -> u8 {
    let inherent = matches!(input.sizing_mode, SizingMode::InherentSize) as u8;
    let c = input.vertical_margins_are_collapsible;
    inherent | ((c.start as u8) << 1) | ((c.end as u8) << 2)
}