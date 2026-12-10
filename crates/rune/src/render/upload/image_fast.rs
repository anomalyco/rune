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
pub(super) const MAX_UNIT_SPAN: f32 = 16_384.0;
/// Upper bound on `|origin|` for clamped (`wrap <= 1`) images and atlas origins, keeping `f32`
/// integer and half-integer arithmetic exact (`<= 2^20`, well below `2^23`).
pub(super) const MAX_CLAMPED_ORIGIN: f32 = 1_048_576.0;
/// Upper bound on `|coord|` for wrapped (`wrap >= 2`) images, keeping `uv_pos` well below
/// `shader.wgsl`'s `1_048_576.0` period-reduction threshold.
pub(super) const MAX_WRAPPED_COORD: f32 = 65_536.0;
/// Allowed `|uv.zw - rect.zw|` residual (`2^-12` px) on clamped 1:1 images, absorbing `f32`
/// rounding in `(x1 - x0) * iw` for exact 1:1 `SurfaceFit::Fill` / `SurfacePlace::unscaled` crops
/// (worst-case bilinear weight delta `< 0.06 / 255`, zero in 8-bit targets).
pub(super) const UNIT_SPAN_EPS: f32 = 1.0 / 4096.0;
const MAX_IMAGE_FLAGS: f32 = 255.0;
const MAX_WRAP_PARAM: f32 = 16.0;

#[inline]
fn is_whole_finite(v: f32) -> bool {
    v.is_finite() && v == v.floor()
}

/// Whether `inst` is a `Kind::Image` aligned 1:1 with the device-pixel grid so single-tap nearest
/// sampling yields the same colour as 4-tap bilinear sampling at every half-integer pixel centre.
#[inline]
pub(crate) fn is_unit_aligned_image(inst: &Instance) -> bool {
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
pub(in crate::render) fn is_promotable_unit_image(inst: &Instance) -> bool {
    if !is_unit_aligned_image(inst) {
        return false;
    }
    let flags = (inst.params[2] + 0.5) as u32;
    (flags & shader_consts::IMAGE_FLAG_NEAREST) == 0
}

/// Finds the tight `[first..=last]` sub-slice of `slice` spanning every promotable 1:1
/// `Kind::Image`, copies only that sub-slice into `scratch` with `IMAGE_FLAG_NEAREST` set, and
/// returns `Some((first, promoted, last + 1))`. Returns `None` without touching `scratch` when no
/// instance qualifies for promotion.
pub(super) fn prepare_promoted_subslice<'a>(
    slice: &'a [Instance],
    scratch: &'a mut Vec<Instance>,
) -> Option<(usize, &'a [Instance], usize)> {
    let first = slice.iter().position(is_promotable_unit_image)?;
    let last = slice[first..].iter().rposition(is_promotable_unit_image).map_or(first, |i| first + i);
    let end = last + 1;
    scratch.clear();
    scratch.extend_from_slice(&slice[first..end]);
    for inst in scratch.iter_mut() {
        if is_promotable_unit_image(inst) {
            let flags = (inst.params[2] + 0.5) as u32 | shader_consts::IMAGE_FLAG_NEAREST;
            inst.params[2] = flags as f32;
        }
    }
    Some((first, scratch.as_slice(), end))
}

/// Returns `slice` borrowed when no instance qualifies for 1:1 single-tap promotion (zero copy),
/// or populates `scratch` with promoted copies and returns it without mutating `slice`.
#[cfg(test)]
pub(super) fn prepare_gpu_slice<'a>(
    slice: &'a [Instance],
    scratch: &'a mut Vec<Instance>,
) -> &'a [Instance] {
    let Some(first) = slice.iter().position(is_promotable_unit_image) else {
        return slice;
    };
    scratch.clear();
    scratch.extend_from_slice(slice);
    for inst in &mut scratch[first..] {
        if is_promotable_unit_image(inst) {
            let flags = (inst.params[2] + 0.5) as u32 | shader_consts::IMAGE_FLAG_NEAREST;
            inst.params[2] = flags as f32;
        }
    }
    scratch.as_slice()
}

/// Writes `slice` at instance index `start`, promoting only the tight `[first..=last]` sub-slice
/// containing 1:1 pixel-aligned `Kind::Image` instances through `scratch` and writing any
/// unpromoted prefix and suffix directly without copying them into `scratch`.
pub(super) fn write_promoted(
    buffer: &wgpu::Buffer,
    staging: &Staging,
    scratch: &mut Vec<Instance>,
    start: usize,
    slice: &[Instance],
) {
    if slice.is_empty() {
        return;
    }
    let stride = std::mem::size_of::<Instance>();
    let Some((first, promoted, end)) = prepare_promoted_subslice(slice, scratch) else {
        let offset = (start * stride) as u64;
        staging.write_buffer(buffer, offset, bytemuck::cast_slice(slice));
        return;
    };
    if first > 0 {
        let offset = (start * stride) as u64;
        staging.write_buffer(buffer, offset, bytemuck::cast_slice(&slice[..first]));
    }
    let mid_offset = ((start + first) * stride) as u64;
    staging.write_buffer(buffer, mid_offset, bytemuck::cast_slice(promoted));
    if end < slice.len() {
        let tail_offset = ((start + end) * stride) as u64;
        staging.write_buffer(buffer, tail_offset, bytemuck::cast_slice(&slice[end..]));
    }
    scratch.clear();
}
