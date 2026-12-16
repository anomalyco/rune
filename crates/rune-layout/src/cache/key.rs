//! Cache key encoding and axis-masking for [`CompactCache`](super::CompactCache).

use crate::geom::{AvailableSpace, Size};
use crate::types::{LayoutInput, RequestedAxis, SizingMode};

const INFINITY_BITS: u32 = f32::INFINITY.to_bits();
const NEG_INFINITY_BITS: u32 = f32::NEG_INFINITY.to_bits();

const SIGN_BIT_1: u64 = 1u64 << 63;
const SIGN_BIT_2: u64 = 1u64 << 31;
const BOTH_SIGN_BITS_MASK: u64 = SIGN_BIT_1 | SIGN_BIT_2;
const NON_SIGN_BITS_MASK: u64 = !BOTH_SIGN_BITS_MASK;

#[inline(always)]
fn normalize_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

#[inline(always)]
fn option_cache_key(input: Option<f32>) -> u32 {
    match input {
        Some(value) => normalize_zero(value).to_bits(),
        None => INFINITY_BITS,
    }
}

#[inline(always)]
fn size_option_cache_key(input: Size<Option<f32>>) -> u64 {
    ((option_cache_key(input.width) as u64) << 32) | (option_cache_key(input.height) as u64)
}

#[inline(always)]
fn available_space_cache_key(input: AvailableSpace) -> u32 {
    match input {
        // Normalize before negating so `Definite(±0.0)` both encode as `-0.0` (`0x8000_0000`),
        // staying disjoint from `Some(±0.0)` (`0x0000_0000`) and `±INFINITY_BITS`.
        AvailableSpace::Definite(value) => (-normalize_zero(value)).to_bits(),
        AvailableSpace::MinContent => NEG_INFINITY_BITS,
        AvailableSpace::MaxContent => INFINITY_BITS,
    }
}

#[inline(always)]
fn mixed_cache_key(kd: Option<f32>, avs: AvailableSpace) -> u32 {
    match kd {
        Some(value) => normalize_zero(value).to_bits(),
        None => available_space_cache_key(avs),
    }
}

/// Maps a `RunMode::ComputeSize` probe's `(known_dimensions, available_space)` into one of 9
/// exhaustive, mutually disjoint direct-mapped buckets (`0..9`):
/// - `0`: `(Some(_), Some(_))`
/// - `1`: `(Some(_), None)` with non-`MinContent` height
/// - `2`: `(Some(_), None)` with `MinContent` height
/// - `3`: `(None, Some(_))` with non-`MinContent` width
/// - `4`: `(None, Some(_))` with `MinContent` width
/// - `5`: `(None, None)` with `MaxContent` width and non-`MinContent` height
/// - `6`: `(None, None)` with `Definite(_)` width and non-`MinContent` height
/// - `7`: `(None, None)` with `MinContent` width
/// - `8`: `(None, None)` with non-`MinContent` width and `MinContent` height
#[inline(always)]
pub(super) const fn compute_cache_slot(
    kd: Size<Option<f32>>,
    avs: Size<AvailableSpace>,
) -> usize {
    use AvailableSpace::{Definite, MaxContent, MinContent};
    match (kd.width.is_some(), kd.height.is_some()) {
        (true, true) => 0,
        (true, false) => match avs.height {
            MinContent => 2,
            Definite(_) | MaxContent => 1,
        },
        (false, true) => match avs.width {
            MinContent => 4,
            Definite(_) | MaxContent => 3,
        },
        (false, false) => match (avs.width, avs.height) {
            (MinContent, _) => 7,
            (Definite(_) | MaxContent, MinContent) => 8,
            (MaxContent, Definite(_) | MaxContent) => 5,
            (Definite(_), Definite(_) | MaxContent) => 6,
        },
    }
}

#[inline(always)]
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
    #[inline(always)]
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

    #[inline(always)]
    pub(super) fn parent_size_values(parent_size: u64) -> u64 {
        parent_size & NON_SIGN_BITS_MASK
    }

    #[inline(always)]
    fn requested_axis_bits(parent_size: u64) -> u64 {
        parent_size & BOTH_SIGN_BITS_MASK
    }

    #[inline(always)]
    pub(super) fn size_is_valid_for(entry_parent_size: u64, query_parent_size: u64) -> bool {
        let entry_axis = Self::requested_axis_bits(entry_parent_size);
        entry_axis == BOTH_SIGN_BITS_MASK
            || entry_axis == Self::requested_axis_bits(query_parent_size)
    }
}

#[inline(always)]
pub(super) fn cache_mode(input: &LayoutInput) -> u8 {
    let inherent = matches!(input.sizing_mode, SizingMode::InherentSize) as u8;
    let c = input.vertical_margins_are_collapsible;
    inherent | ((c.start as u8) << 1) | ((c.end as u8) << 2)
}