//! Cache key encoding and axis-masking for [`CompactCache`](super::CompactCache).

use crate::geom::{AvailableSpace, Size};
use crate::types::{LayoutInput, RequestedAxis, SizingMode};

const CANON_NAN_BITS: u32 = 0x7FC0_0000;
const NONE_BITS: u32 = 0x7FC0_0001;
const MIN_CONTENT_BITS: u32 = 0x7FC0_0002;
const MAX_CONTENT_BITS: u32 = 0x7FC0_0003;
const NEG_INF_31_BITS: u32 = 0x7FC0_0004;

const SIGN_BIT_1: u64 = 1u64 << 63;
const SIGN_BIT_2: u64 = 1u64 << 31;
const BOTH_SIGN_BITS_MASK: u64 = SIGN_BIT_1 | SIGN_BIT_2;
const NON_SIGN_BITS_MASK: u64 = !BOTH_SIGN_BITS_MASK;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn float_cache_key(value: f32) -> u32 {
    if value.is_nan() {
        CANON_NAN_BITS
    } else if value == 0.0 {
        0
    } else {
        value.to_bits()
    }
}

/// Encodes an optional `parent_size` axis into 31 bits (bit 31 stays clear so `SIGN_BIT_1` and
/// `SIGN_BIT_2` remain reserved for [`RequestedAxis`]). Returns `None` for negative finite values
/// so callers bypass caching cleanly with zero collisions.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn option_cache_key_31(input: Option<f32>) -> Option<u32> {
    match input {
        None => Some(NONE_BITS),
        Some(value) if value.is_nan() => Some(CANON_NAN_BITS),
        Some(value) if value == 0.0 => Some(0),
        Some(value) if value == f32::NEG_INFINITY => Some(NEG_INF_31_BITS),
        Some(value) if value.is_sign_negative() => None,
        Some(value) => Some(value.to_bits()),
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn size_option_cache_key_31(input: Size<Option<f32>>) -> Option<u64> {
    let w = option_cache_key_31(input.width)? as u64;
    let h = option_cache_key_31(input.height)? as u64;
    Some((w << 32) | h)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn available_space_cache_key(input: AvailableSpace) -> u32 {
    match input {
        AvailableSpace::Definite(value) => float_cache_key(value),
        AvailableSpace::MinContent => MIN_CONTENT_BITS,
        AvailableSpace::MaxContent => MAX_CONTENT_BITS,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn mixed_cache_key(kd: Option<f32>, avs: AvailableSpace) -> u32 {
    match kd {
        Some(value) => float_cache_key(value),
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
pub(super) fn size_mixed_cache_key(kd: Size<Option<f32>>, avs: Size<AvailableSpace>) -> u64 {
    ((mixed_cache_key(kd.width, avs.width) as u64) << 32)
        | (mixed_cache_key(kd.height, avs.height) as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CacheKey {
    pub(super) kd_available_space: u64,
    pub(super) parent_size: u64,
    pub(super) kd_def: u8,
    pub(super) kd_some: u8,
}

impl CacheKey {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn from_input_masked(
        input: &LayoutInput,
        ignore_parent_w: bool,
        ignore_parent_h: bool,
    ) -> Option<Self> {
        let parent_size = Size {
            width: if ignore_parent_w { None } else { input.parent_size.width },
            height: if ignore_parent_h { None } else { input.parent_size.height },
        };
        let parent_bits = size_option_cache_key_31(parent_size)?;
        debug_assert_eq!(parent_bits & BOTH_SIGN_BITS_MASK, 0);
        let extra_bits = match input.axis {
            RequestedAxis::Horizontal => SIGN_BIT_1,
            RequestedAxis::Vertical => SIGN_BIT_2,
            RequestedAxis::Both => SIGN_BIT_1 | SIGN_BIT_2,
        };
        let def_w =
            input.known_dimensions_are_definite.width || input.known_dimensions.width.is_none();
        let def_h =
            input.known_dimensions_are_definite.height || input.known_dimensions.height.is_none();
        let kd_some = (input.known_dimensions.width.is_some() as u8)
            | ((input.known_dimensions.height.is_some() as u8) << 1);
        Some(Self {
            kd_available_space: size_mixed_cache_key(input.known_dimensions, input.available_space),
            parent_size: parent_bits | extra_bits,
            kd_def: (def_w as u8) | ((def_h as u8) << 1),
            kd_some,
        })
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