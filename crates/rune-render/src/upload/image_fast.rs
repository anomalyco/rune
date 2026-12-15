//! Single-tap promotion for exact 1:1 device-pixel-aligned `Kind::Image` instances during GPU
//! instance-buffer upload.
//!
//! In `shader.wgsl`, default `ImageFilter::Linear` executes four manual `textureLoad`s per
//! fragment—plus four `srgb_encode` (`pow`) calls on `srgb_blend` targets such as Android's
//! `Rgba8Unorm` swapchain—whereas `IMAGE_FLAG_NEAREST` executes one. When an image maps one
//! whole texel to one device pixel at an integer origin (`projection.xy` is `0` on the main
//! framebuffer and `.floor()`ed on every offscreen layer target, and `@builtin(position).xy` sits
//! at exact half-integer pixel centres), every fragment's bilinear weight lands at `f = (0, 0)`,
//! so setting `IMAGE_FLAG_NEAREST` on the uploaded copy is mathematically equivalent without
//! altering `RuntimeCore::instances`, `Damage` baselines, or precompiled shader binaries.

use rune_staging::Staging;

use super::{Instance, KIND_IMAGE, shader_consts};

/// Upper bound on promoted image width/height (device pixels / texels).
pub const MAX_UNIT_SPAN: f32 = 16_384.0;
/// Upper bound on `|origin|` for clamped (`wrap <= 1`) images and atlas origins, keeping `f32`
/// integer and half-integer arithmetic exact (`<= 2^20`, well below `2^23`).
pub const MAX_CLAMPED_ORIGIN: f32 = 1_048_576.0;
/// Upper bound on `|coord|` for wrapped (`wrap >= 2`) images, keeping `uv_pos` well below
/// `shader.wgsl`'s `1_048_576.0` period-reduction threshold.
pub const MAX_WRAPPED_COORD: f32 = 65_536.0;
/// Allowed `|uv.zw - rect.zw|` residual (`2^-12` px) on clamped 1:1 images, absorbing `f32`
/// rounding in `(x1 - x0) * iw` for exact 1:1 `SurfaceFit::Fill` / `SurfacePlace::unscaled` crops
/// (worst-case bilinear weight delta `< 0.06 / 255`, zero in 8-bit targets).
pub const UNIT_SPAN_EPS: f32 = 1.0 / 4096.0;
const MAX_IMAGE_FLAGS: f32 = 255.0;
const MAX_WRAP_PARAM: f32 = 16.0;

#[inline]
fn is_whole_finite(v: f32) -> bool {
    v.is_finite() && v == v.floor()
}

/// Whether `inst` is a `Kind::Image` aligned 1:1 with the device-pixel grid so single-tap nearest
/// sampling yields the same colour as 4-tap bilinear sampling at every half-integer pixel centre.
#[inline]
pub fn is_unit_aligned_image(inst: &Instance) -> bool {
    if inst.params[1] != KIND_IMAGE {
        return false;
    }
    if !(0.0..=MAX_IMAGE_FLAGS).contains(&inst.params[2])
        || !(0.0..=MAX_WRAP_PARAM).contains(&inst.params[3])
    {
        return false;
    }
    let wrap = (inst.params[3] + 0.5) as u32;
    let uv = inst.uv;
    if !is_whole_finite(uv[0])
        || !is_whole_finite(uv[1])
        || uv[0] < 0.0
        || uv[1] < 0.0
        || uv[0] > MAX_CLAMPED_ORIGIN
        || uv[1] > MAX_CLAMPED_ORIGIN
        || !uv[2].is_finite()
        || !uv[3].is_finite()
    {
        return false;
    }
    if wrap <= 1 {
        let r = inst.rect;
        is_whole_finite(r[0])
            && is_whole_finite(r[1])
            && is_whole_finite(r[2])
            && is_whole_finite(r[3])
            && r[0].abs() <= MAX_CLAMPED_ORIGIN
            && r[1].abs() <= MAX_CLAMPED_ORIGIN
            && (1.0..=MAX_UNIT_SPAN).contains(&r[2])
            && (1.0..=MAX_UNIT_SPAN).contains(&r[3])
            && (uv[2] - r[2]).abs() <= UNIT_SPAN_EPS
            && (uv[3] - r[3]).abs() <= UNIT_SPAN_EPS
    } else {
        let b = inst.border;
        let r = inst.rect;
        is_whole_finite(b[0])
            && is_whole_finite(b[1])
            && is_whole_finite(b[2])
            && is_whole_finite(b[3])
            && (1.0..=MAX_UNIT_SPAN).contains(&b[2])
            && (1.0..=MAX_UNIT_SPAN).contains(&b[3])
            && uv[2] == b[2]
            && uv[3] == b[3]
            && b[0].abs() <= MAX_WRAPPED_COORD
            && b[1].abs() <= MAX_WRAPPED_COORD
            && r.iter().all(|v| v.is_finite())
            && r[0].abs() <= MAX_WRAPPED_COORD
            && r[1].abs() <= MAX_WRAPPED_COORD
            && (r[0] + r[2]).abs() <= MAX_WRAPPED_COORD
            && (r[1] + r[3]).abs() <= MAX_WRAPPED_COORD
    }
}

/// Whether `inst` is a 1:1 device-pixel-aligned `Kind::Image` whose `IMAGE_FLAG_NEAREST` bit is
/// currently unset and should be promoted on GPU upload.
#[inline]
pub fn is_promotable_unit_image(inst: &Instance) -> bool {
    if !is_unit_aligned_image(inst) {
        return false;
    }
    let flags = (inst.params[2] + 0.5) as u32;
    (flags & shader_consts::IMAGE_FLAG_NEAREST) == 0
}

const KIND_IMAGE_BITS: u32 = KIND_IMAGE.to_bits();

/// Classification of promotable 1:1 `Kind::Image` instances observed while walking a dirty upload
/// span for diff, rebatch, occlusion, or block-hash metadata.
///
/// Avoids a redundant second pass over `slice` during upload when the required dirty-span walk
/// already inspected the full span (`ProvenNone` / `Bounds`) or an initial prefix (`Prefix`) before
/// an early exit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpanImageScan {
    /// Every instance in the span was inspected and proven non-promotable. Upload writes the raw
    /// slice directly to staging without rescanning or touching `scratch`.
    ProvenNone,
    /// Every instance in the span was inspected and every promotable 1:1 `Kind::Image` lies within
    /// the exact inclusive relative range `first..=last` (`first <= last < slice.len()`).
    Bounds { first: usize, last: usize },
    /// Only the prefix `0..scanned` was inspected before an early exit; `bounds` holds the exact
    /// promotable bounds within `0..scanned`, so upload scans only the unvisited tail `scanned..`.
    Prefix { scanned: usize, bounds: Option<(usize, usize)> },
    /// No prior inspection occurred; fall back to scanning the full span.
    #[default]
    Unknown,
}

impl SpanImageScan {
    /// Observes one instance at span-relative `offset` while walking a dirty span.
    ///
    /// Non-image records pay only a single `u32` tag comparison against [`KIND_IMAGE`].
    #[inline(always)]
    pub fn observe(&mut self, offset: usize, inst: &Instance) {
        if inst.params[1].to_bits() == KIND_IMAGE_BITS && is_promotable_unit_image(inst) {
            self.record_promotable(offset);
        }
    }

    /// Records a known-promotable instance at span-relative `offset`.
    #[inline]
    pub fn record_promotable(&mut self, offset: usize) {
        match *self {
            Self::ProvenNone => *self = Self::Bounds { first: offset, last: offset },
            Self::Bounds { ref mut first, ref mut last } => {
                if offset < *first {
                    *first = offset;
                }
                if offset > *last {
                    *last = offset;
                }
            }
            Self::Prefix { .. } | Self::Unknown => {}
        }
    }

    /// Converts an in-progress full-span scan that stopped early before `offset` into a
    /// [`Self::Prefix`] (or [`Self::Unknown`] when `offset == 0`) so only `offset..` is scanned.
    #[inline]
    pub const fn truncated_at(self, offset: usize) -> Self {
        if offset == 0 {
            return Self::Unknown;
        }
        match self {
            Self::ProvenNone => Self::Prefix { scanned: offset, bounds: None },
            Self::Bounds { first, last } => Self::Prefix { scanned: offset, bounds: Some((first, last)) },
            Self::Prefix { .. } | Self::Unknown => self,
        }
    }

    /// Merges a contiguous trailing slice's scan (`next`, indexed relative to `prefix_len`) into
    /// `self` (indexed relative to `0..prefix_len`).
    #[inline]
    pub fn merge_shifted(&mut self, prefix_len: usize, next: Self) {
        *self = match (*self, next) {
            (Self::ProvenNone, Self::ProvenNone) => Self::ProvenNone,
            (Self::ProvenNone, Self::Bounds { first, last }) => Self::Bounds {
                first: prefix_len + first,
                last: prefix_len + last,
            },
            (Self::Bounds { first, last }, Self::ProvenNone) => Self::Bounds { first, last },
            (Self::Bounds { first, .. }, Self::Bounds { last, .. }) => Self::Bounds {
                first,
                last: prefix_len + last,
            },
            (Self::ProvenNone, Self::Prefix { scanned, bounds }) => Self::Prefix {
                scanned: prefix_len + scanned,
                bounds: bounds.map(|(f, l)| (prefix_len + f, prefix_len + l)),
            },
            (Self::Bounds { first, last }, Self::Prefix { scanned, bounds }) => Self::Prefix {
                scanned: prefix_len + scanned,
                bounds: Some((first, bounds.map_or(last, |(_, l)| prefix_len + l))),
            },
            (Self::ProvenNone, Self::Unknown) => {
                if prefix_len == 0 {
                    Self::Unknown
                } else {
                    Self::Prefix { scanned: prefix_len, bounds: None }
                }
            }
            (Self::Bounds { first, last }, Self::Unknown) => Self::Prefix {
                scanned: prefix_len,
                bounds: Some((first, last)),
            },
            (Self::Prefix { scanned, bounds }, _) => Self::Prefix { scanned, bounds },
            (Self::Unknown, _) => Self::Unknown,
        };
    }
}

#[inline]
fn find_promotable_bounds(slice: &[Instance]) -> Option<(usize, usize)> {
    let first = slice.iter().position(is_promotable_unit_image)?;
    let last = slice[first..].iter().rposition(is_promotable_unit_image).map_or(first, |i| first + i);
    Some((first, last))
}

#[inline]
fn resolve_promotable_bounds(slice: &[Instance], scan: SpanImageScan) -> Option<(usize, usize)> {
    match scan {
        SpanImageScan::ProvenNone => {
            debug_assert!(
                !slice.iter().any(is_promotable_unit_image),
                "SpanImageScan::ProvenNone passed for a span containing a promotable image"
            );
            None
        }
        SpanImageScan::Bounds { first, last } => {
            debug_assert!(
                first <= last
                    && last < slice.len()
                    && is_promotable_unit_image(&slice[first])
                    && is_promotable_unit_image(&slice[last])
                    && !slice[..first].iter().any(is_promotable_unit_image)
                    && !slice[last + 1..].iter().any(is_promotable_unit_image),
                "SpanImageScan::Bounds {{ first: {first}, last: {last} }} must match exact promotable bounds"
            );
            if first <= last && last < slice.len() {
                Some((first, last))
            } else {
                find_promotable_bounds(slice)
            }
        }
        SpanImageScan::Prefix { scanned, bounds } => {
            let scanned = scanned.min(slice.len());
            match bounds {
                None => {
                    debug_assert!(
                        !slice[..scanned].iter().any(is_promotable_unit_image),
                        "SpanImageScan::Prefix claimed no promotable images in 0..{scanned}"
                    );
                    let rel = slice[scanned..].iter().position(is_promotable_unit_image)?;
                    let first = scanned + rel;
                    let last = slice[first..]
                        .iter()
                        .rposition(is_promotable_unit_image)
                        .map_or(first, |i| first + i);
                    Some((first, last))
                }
                Some((first, prev_last)) => {
                    debug_assert!(
                        first <= prev_last
                            && prev_last < scanned
                            && is_promotable_unit_image(&slice[first])
                            && is_promotable_unit_image(&slice[prev_last])
                            && !slice[..first].iter().any(is_promotable_unit_image)
                            && !slice[prev_last + 1..scanned].iter().any(is_promotable_unit_image),
                        "SpanImageScan::Prefix bounds ({first}..={prev_last}) invalid for scanned={scanned}"
                    );
                    if first <= prev_last && prev_last < scanned {
                        let last = slice[scanned..]
                            .iter()
                            .rposition(is_promotable_unit_image)
                            .map_or(prev_last, |i| scanned + i);
                        Some((first, last))
                    } else {
                        find_promotable_bounds(slice)
                    }
                }
            }
        }
        SpanImageScan::Unknown => find_promotable_bounds(slice),
    }
}

fn promote_bounded_subslice<'a>(
    slice: &'a [Instance],
    scratch: &'a mut Vec<Instance>,
    first: usize,
    last: usize,
) -> (usize, &'a [Instance], usize) {
    let end = last + 1;
    scratch.clear();
    scratch.extend_from_slice(&slice[first..end]);
    for inst in scratch.iter_mut() {
        if is_promotable_unit_image(inst) {
            let flags = (inst.params[2] + 0.5) as u32 | shader_consts::IMAGE_FLAG_NEAREST;
            inst.params[2] = flags as f32;
        }
    }
    (first, scratch.as_slice(), end)
}

/// Finds the tight `[first..=last]` sub-slice of `slice` spanning every promotable 1:1
/// `Kind::Image` using prior `scan` knowledge, copies only that sub-slice into `scratch` with
/// `IMAGE_FLAG_NEAREST` set, and returns `Some((first, promoted, last + 1))`. Returns `None`
/// without touching `scratch` when no instance qualifies for promotion.
pub fn prepare_promoted_subslice_with_scan<'a>(
    slice: &'a [Instance],
    scratch: &'a mut Vec<Instance>,
    scan: SpanImageScan,
) -> Option<(usize, &'a [Instance], usize)> {
    let (first, last) = resolve_promotable_bounds(slice, scan)?;
    Some(promote_bounded_subslice(slice, scratch, first, last))
}

/// Finds the tight `[first..=last]` sub-slice of `slice` spanning every promotable 1:1
/// `Kind::Image`, copies only that sub-slice into `scratch` with `IMAGE_FLAG_NEAREST` set, and
/// returns `Some((first, promoted, last + 1))`. Returns `None` without touching `scratch` when no
/// instance qualifies for promotion.
pub fn prepare_promoted_subslice<'a>(
    slice: &'a [Instance],
    scratch: &'a mut Vec<Instance>,
) -> Option<(usize, &'a [Instance], usize)> {
    prepare_promoted_subslice_with_scan(slice, scratch, SpanImageScan::Unknown)
}

/// Emits `(byte_offset, bytes)` spans for `slice` starting at instance index `start`, using prior
/// `scan` classification to skip rescanning proven non-image spans (or jump directly to exact
/// promotable bounds) while falling back to full scanning for [`SpanImageScan::Unknown`].
pub fn write_promoted_with_scan(
    scratch: &mut Vec<Instance>,
    start: usize,
    slice: &[Instance],
    scan: SpanImageScan,
    mut write_span: impl FnMut(u64, &[u8]),
) {
    write_promoted_with_scan_dyn(scratch, start, slice, scan, &mut write_span);
}

pub(crate) fn write_promoted_with_scan_dyn(
    scratch: &mut Vec<Instance>,
    start: usize,
    slice: &[Instance],
    scan: SpanImageScan,
    write_span: &mut dyn FnMut(u64, &[u8]),
) {
    if slice.is_empty() {
        return;
    }
    let stride = std::mem::size_of::<Instance>();
    let Some((first, promoted, end)) = prepare_promoted_subslice_with_scan(slice, scratch, scan) else {
        write_span((start * stride) as u64, bytemuck::cast_slice(slice));
        return;
    };
    if first > 0 {
        write_span((start * stride) as u64, bytemuck::cast_slice(&slice[..first]));
    }
    write_span(((start + first) * stride) as u64, bytemuck::cast_slice(promoted));
    if end < slice.len() {
        write_span(((start + end) * stride) as u64, bytemuck::cast_slice(&slice[end..]));
    }
    scratch.clear();
}

/// Emits `(byte_offset, bytes)` spans for `slice` starting at instance index `start`, promoting
/// only the tight `[first..=last]` sub-slice containing 1:1 pixel-aligned `Kind::Image` instances
/// through `scratch` and emitting any unpromoted prefix and suffix directly.
pub fn write_promoted_with(
    scratch: &mut Vec<Instance>,
    start: usize,
    slice: &[Instance],
    write_span: impl FnMut(u64, &[u8]),
) {
    write_promoted_with_scan(scratch, start, slice, SpanImageScan::Unknown, write_span);
}

/// Writes `slice` at instance index `start` using prior [`SpanImageScan`] classification, writing
/// proven non-image spans directly to `staging` and promoting only the tight `[first..=last]`
/// sub-slice when promotable 1:1 `Kind::Image` instances are present.
pub fn write_promoted_classified(
    buffer: &rune_gpu::Buffer,
    staging: &Staging,
    scratch: &mut Vec<Instance>,
    start: usize,
    slice: &[Instance],
    scan: SpanImageScan,
) {
    write_promoted_with_scan(scratch, start, slice, scan, |offset, bytes| {
        staging.write_buffer(buffer, offset, bytes);
    });
}

/// Writes `slice` at instance index `start`, promoting only the tight `[first..=last]` sub-slice
/// containing 1:1 pixel-aligned `Kind::Image` instances through `scratch` and writing any
/// unpromoted prefix and suffix directly without copying them into `scratch`.
pub fn write_promoted(
    buffer: &rune_gpu::Buffer,
    staging: &Staging,
    scratch: &mut Vec<Instance>,
    start: usize,
    slice: &[Instance],
) {
    write_promoted_classified(buffer, staging, scratch, start, slice, SpanImageScan::Unknown);
}
