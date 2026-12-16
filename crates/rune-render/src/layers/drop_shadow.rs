//! Lazy GPU alpha-blur & composite pipeline for alpha-cast drop shadows (`El::drop_shadow`).
//!
//! Renders the element subtree sharp into its isolated layer target, runs a separable Gaussian
//! over the layer's alpha channel into compact `R8Unorm` textures (at `layer_blur`'s scaled
//! intermediate resolution, reusing cached blur outputs keyed by translation-invariant content
//! hash + sigma so pans re-blur 0 times), and composites each tinted, offset shadow underneath
//! the sharp layer in one composite draw.

mod encode;
mod gpu;
mod pipelines;
#[cfg(test)]
mod tests;
mod wgsl;

use std::cmp::Reverse;
use std::hash::Hasher;
use std::mem::{offset_of, size_of};
use std::ops::Range;

use bytemuck::Zeroable;

pub use gpu::DropShadowState;
pub use pipelines::{DropShadowPipelines, blur_bind_entries, composite_bind_entries};
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub use pipelines::{drop_shadow_alpha_blur_abi_hash, drop_shadow_composite_abi_hash};
pub(crate) use pipelines::{compile_blur_wgsl_now, compile_composite_wgsl_now};
pub use wgsl::{ALPHA_BLUR_WGSL, COMPOSITE_WGSL, composite_source};

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying alpha-cast drop
/// shadows (distinct from `0.0` plain, `1.0` `El::cache`, `2.0` `El::shader`, `3.0` affine,
/// `4.0` linear alpha mask, `5.0` perspective, `6.0` motion blur, and `7.0` scroll-fade blur).
pub const LAYER_DROP_SHADOW_PARAM: f32 = 8.0;

/// Maximum alpha-cast drop shadows carried on a single element (`u16` bitmask).
pub const MAX_DROP_SHADOWS: usize = 16;

/// Maximum distinct non-zero blur sigmas bound simultaneously in one composite draw.
pub const MAX_DROP_SHADOW_BLUR_SLOTS: usize = 4;

/// Maximum Gaussian standard deviation in device pixels (matches `layer_blur::MAX_SIGMA`).
pub const MAX_DROP_SHADOW_SIGMA: f32 = crate::layer_blur::MAX_SIGMA;

/// Maximum half-kernel taps for `DropShadowBlurUniforms` (matches `layer_blur`).
const BLUR_TAPS: usize = crate::instance::shader_consts::LAYER_BLUR_TAPS;
/// Bucket granularity for `R8Unorm` alpha-blur textures (matches `layer_blur::WORK_BUCKET`).
pub(super) const BLUR_BUCKET: u32 = 64;
/// Maximum spare `R8Unorm` textures parked for reuse.
pub(super) const MAX_SPARE_R8: usize = 64;
/// Frames an unused cached alpha-blur entry stays warm before eviction.
pub(super) const BLUR_CACHE_GRACE_FRAMES: u64 = 8;
/// Frames an unused parked `R8Unorm` spare stays warm before release.
pub(super) const SPARE_R8_IDLE_FRAMES: u64 = BLUR_CACHE_GRACE_FRAMES;
/// Frames an unused shared `work_r8` scratch texture stays warm before release.
pub(super) const WORK_R8_IDLE_FRAMES: u64 = BLUR_CACHE_GRACE_FRAMES;
/// Maximum total logical bytes parked in `spare_r8` (2 MiB native, 1 MiB `wasm32`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MAX_SPARE_R8_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum total logical bytes parked in `spare_r8` (2 MiB native, 1 MiB `wasm32`).
#[cfg(target_arch = "wasm32")]
pub(super) const MAX_SPARE_R8_BYTES: u64 = 1024 * 1024;
/// Maximum logical bytes retained for an idle shared `work_r8` texture (larger spikes drop immediately).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MAX_WORK_R8_RETAIN_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum logical bytes retained for an idle shared `work_r8` texture (larger spikes drop immediately).
#[cfg(target_arch = "wasm32")]
pub(super) const MAX_WORK_R8_RETAIN_BYTES: u64 = 1024 * 1024;
const MAX_BLUR_JOBS_POOL: usize = 64;

#[inline]
fn clean_f32(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

#[inline]
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

#[inline]
pub(super) fn checked_bucket_r8(extent: [f32; 2], max_dim: u32) -> Option<[u32; 2]> {
    if max_dim == 0 { return None; }
    let mut out = [0u32; 2];
    for k in 0..2 {
        let v = extent[k];
        if !v.is_finite() || v <= 0.0 || v > max_dim as f32 { return None; }
        let px = (v.ceil() as u32).clamp(1, max_dim);
        out[k] = px.checked_next_multiple_of(BLUR_BUCKET).unwrap_or(max_dim).min(max_dim);
    }
    Some(out)
}

#[inline]
pub(super) fn r8_dims_fit(have: [u32; 2], want: [u32; 2]) -> bool {
    want[0] > 0 && want[1] > 0 && have[0] >= want[0] && have[1] >= want[1]
        && u64::from(have[0]) * u64::from(have[1]) <= 2u64.saturating_mul(u64::from(want[0]) * u64::from(want[1]))
}

#[inline]
pub(super) fn checked_viewport(used: [f32; 2], target_size: [u32; 2]) -> Option<[f32; 2]> {
    if target_size[0] == 0 || target_size[1] == 0
        || !used[0].is_finite() || !used[1].is_finite()
        || used[0] <= 0.0 || used[1] <= 0.0
        || used[0] > target_size[0] as f32 || used[1] > target_size[1] as f32
    {
        return None;
    }
    Some(used)
}

#[inline]
pub(super) fn should_retain_work_r8(bytes: u64, last_used: u64, stamp: u64, in_flight: bool) -> bool {
    !in_flight && bytes <= MAX_WORK_R8_RETAIN_BYTES && stamp.saturating_sub(last_used) < WORK_R8_IDLE_FRAMES
}

/// One resolved alpha-cast drop shadow entry in device pixels and target blend-space colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DropShadowEntry {
    /// Shadow offset `[dx, dy]` in device pixels.
    pub offset_px: [f32; 2],
    /// Gaussian standard deviation in device pixels (`blur * eff_scale * 0.5`, clamped to `0.0..=MAX_DROP_SHADOW_SIGMA`).
    pub sigma_px: f32,
    /// Premultiplied tint colour `[r, g, b, a]` in the active blend space (`srgb_blend`).
    pub color: [f32; 4],
}

impl Default for DropShadowEntry {
    fn default() -> Self { Self { offset_px: [0.0; 2], sigma_px: 0.0, color: [0.0; 4] } }
}

impl DropShadowEntry {
    #[inline]
    pub fn sanitized(self) -> Option<Self> {
        let color = self.color.map(clean_f32);
        if color[3] <= 0.0 { return None; }
        let offset_px = self.offset_px.map(clean_f32);
        let sigma_px = if self.sigma_px.is_finite() && self.sigma_px > 0.0 { self.sigma_px.min(MAX_DROP_SHADOW_SIGMA) } else { 0.0 };
        Some(Self { offset_px, sigma_px, color })
    }
}

/// Hashes translation-invariant shadow state (`box_size`, active entries, outward `reach_px`).
/// Absolute `box_rect[0..2]` lives on `marker.rect` (hashed relative to enclosing origins by
/// `Instance::hash_relative`), keeping `state_hash` and `marker.uv` invariant under uniform pan.
fn hash_drop_shadow_state(
    box_size: [f32; 2], count: u8, shadows: &[DropShadowEntry; MAX_DROP_SHADOWS], reach_px: [f32; 4],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in box_size { h.write_u32(canon_bits(v)); }
    h.write_u8(count);
    for sh in &shadows[..usize::from(count).min(MAX_DROP_SHADOWS)] {
        for v in sh.offset_px { h.write_u32(canon_bits(v)); }
        h.write_u32(canon_bits(sh.sigma_px));
        for v in sh.color { h.write_u32(canon_bits(v)); }
    }
    for v in reach_px { h.write_u32(canon_bits(v)); }
    h.finish()
}

/// Per-layer alpha-cast drop shadow record emitted beside `Runtime::instances`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerDropShadowDraw {
    /// Index of the opening `Kind::Layer` marker in the frame's `Instance` stream.
    pub layer_instance: u32,
    /// Element border box `[x, y, w, h]` in window/local device pixels.
    pub box_rect: [f32; 4],
    /// Number of active entries in [`Self::shadows`] (`1..=MAX_DROP_SHADOWS`).
    pub count: u8,
    /// Active alpha-cast shadow entries in painter order (entry 0 deepest; last entry closest
    /// underneath the sharp element). Entries `>= count` are zeroed.
    pub shadows: [DropShadowEntry; MAX_DROP_SHADOWS],
    /// Maximum outward reach `[left, top, right, bottom]` in device pixels extending past the
    /// sharp layer (`|offset| + 3*sigma`).
    pub reach_px: [f32; 4],
    /// Translation-invariant canonical bitwise hash (`box_rect[2..4]`, active shadows, `reach_px`)
    /// packed into the opening `Kind::Layer` marker's `uv` so instance diffing detects every shadow
    /// change immediately without breaking pan-invariant relative hashing.
    pub state_hash: u64,
}

impl LayerDropShadowDraw {
    /// Builds a sanitized `LayerDropShadowDraw`, or returns `None` if no entry has positive alpha.
    pub fn new(layer_instance: u32, box_rect: [f32; 4], raw: &[DropShadowEntry]) -> Option<Self> {
        let box_rect = box_rect.map(clean_f32);
        let mut shadows = [DropShadowEntry::default(); MAX_DROP_SHADOWS];
        let mut count = 0usize;
        let mut reach_px = [0.0f32; 4];
        for entry in raw.iter().copied() {
            if count >= MAX_DROP_SHADOWS {
                break;
            }
            let Some(clean) = entry.sanitized() else {
                continue;
            };
            let pad = (3.0 * clean.sigma_px).ceil();
            reach_px[0] = reach_px[0].max((-clean.offset_px[0]).max(0.0) + pad);
            reach_px[1] = reach_px[1].max((-clean.offset_px[1]).max(0.0) + pad);
            reach_px[2] = reach_px[2].max(clean.offset_px[0].max(0.0) + pad);
            reach_px[3] = reach_px[3].max(clean.offset_px[1].max(0.0) + pad);
            shadows[count] = clean;
            count += 1;
        }
        if count == 0 {
            return None;
        }
        let count_u8 = count as u8;
        let state_hash = hash_drop_shadow_state([box_rect[2], box_rect[3]], count_u8, &shadows, reach_px);
        Some(Self { layer_instance, box_rect, count: count_u8, shadows, reach_px, state_hash })
    }

    /// Active shadow entries in painter order.
    #[inline]
    pub fn entries(&self) -> &[DropShadowEntry] {
        &self.shadows[..usize::from(self.count).min(MAX_DROP_SHADOWS)]
    }

    /// Translates the element box in device pixels (used by isolated subtree captures).
    /// `state_hash` is translation-invariant (position lives in `box_rect[0..2]` / `marker.rect`).
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.box_rect[0] = clean_f32(self.box_rect[0] + dx);
        self.box_rect[1] = clean_f32(self.box_rect[1] + dy);
    }

    /// Hashes this draw's box and shadow parameters relative to `origin` (1/64 px quantization
    /// matching `Instance::hash_relative`) so an enclosing layer's blur cache key stays invariant
    /// under uniform pans while invalidating on relative moves, resizes, or shadow parameter edits.
    pub(super) fn hash_relative<H: Hasher>(&self, origin: [f32; 2], h: &mut H) {
        let q = |v: f32| (v * 64.0).round() as i64;
        h.write_i64(q(self.box_rect[0] - origin[0]));
        h.write_i64(q(self.box_rect[1] - origin[1]));
        h.write_i64(q(self.box_rect[2]));
        h.write_i64(q(self.box_rect[3]));
        h.write_u8(self.count);
        for sh in self.entries() {
            for v in sh.offset_px { h.write_u32(canon_bits(v)); }
            h.write_u32(canon_bits(sh.sigma_px));
            for v in sh.color { h.write_u32(canon_bits(v)); }
        }
        for v in self.reach_px { h.write_u32(canon_bits(v)); }
    }

    /// Shifts `layer_instance` when earlier instances are inserted at `at`.
    #[inline]
    pub fn shift_instances_from(&mut self, at: u32, delta: u32) {
        if self.layer_instance >= at {
            self.layer_instance = self.layer_instance.saturating_add(delta);
        }
    }

    /// Deduplicates every distinct non-zero blur sigma (up to [`MAX_DROP_SHADOWS`]) without
    /// cap-aliasing and maps each shadow entry to either `-1` (sharp / `sigma == 0`) or
    /// `0..distinct_len`.
    pub fn resolve_sigma_slots(&self) -> ([f32; MAX_DROP_SHADOWS], usize, [i8; MAX_DROP_SHADOWS]) {
        let mut sigmas = [0.0f32; MAX_DROP_SHADOWS];
        let mut distinct = 0usize;
        let mut map = [-1i8; MAX_DROP_SHADOWS];
        for (i, sh) in self.entries().iter().enumerate() {
            if sh.sigma_px <= 0.0 {
                map[i] = -1;
                continue;
            }
            let bits = canon_bits(sh.sigma_px);
            if let Some(slot) = (0..distinct).find(|&k| canon_bits(sigmas[k]) == bits) {
                map[i] = slot as i8;
            } else {
                sigmas[distinct] = sh.sigma_px;
                map[i] = distinct as i8;
                distinct += 1;
            }
        }
        (sigmas, distinct, map)
    }
}

/// Computes the padded blur extent `[padded_w, padded_h]` and reduced intermediate dimensions
/// `[reduced_w, reduced_h]` for a content size `[cw, ch]` and Gaussian `sigma` (matching
/// `layer_blur::reduced_extent`).
#[inline]
pub fn blur_dimensions(content_size: [u32; 2], sigma: f32) -> (f32, [f32; 2], [f32; 2]) {
    let sigma = sigma.clamp(0.001, MAX_DROP_SHADOW_SIGMA);
    let pad = (3.0 * sigma).ceil();
    let padded = [
        (content_size[0].max(1) as f32) + 2.0 * pad,
        (content_size[1].max(1) as f32) + 2.0 * pad,
    ];
    let reduction = (sigma / 3.0).clamp(1.0, 8.0);
    let reduced = padded.map(|v| (v / reduction).ceil().max(1.0));
    (pad, padded, reduced)
}

/// Builds the linear-tap Gaussian kernel weights for `DropShadowBlurUniforms` (matching
/// `layer_blur::kernel`).
pub fn build_gaussian_uniforms(sigma: f32) -> DropShadowBlurUniforms {
    let sigma = sigma.max(1e-3);
    let radius = (3.0 * sigma).ceil() as usize;
    let weight = |x: usize| {
        let d = x as f32 / sigma;
        (-0.5 * d * d).exp()
    };
    let sum = 1.0 + 2.0 * (1..=radius).map(weight).sum::<f32>();
    let mut u = DropShadowBlurUniforms::zeroed();
    u.taps[0][1] = 1.0 / sum;
    let mut count = 1usize;
    let mut x = 1usize;
    while x <= radius && count < BLUR_TAPS {
        let a = weight(x);
        let b = if x < radius { weight(x + 1) } else { 0.0 };
        let w = a + b;
        if w > 0.0 {
            u.taps[count] = [x as f32 + b / w, w / sum, 0.0, 0.0];
            count += 1;
        }
        x += 2;
    }
    u.config[3] = count as f32;
    u
}

/// GPU uniform block matching `DropShadowBlurUniforms` in [`ALPHA_BLUR_WGSL`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DropShadowBlurUniforms {
    /// `[used_w, used_h, mode (0=r8 H, 1=r8 V, 2=rgba prefilter, 3=rgba H), tap_count]`.
    pub config: [f32; 4],
    /// `[scale_x, scale_y, pad_px, additive (0.0 or 1.0)]`.
    pub mapping: [f32; 4],
    /// `[src_offset_x, src_offset_y, src_w, src_h]`.
    pub src_info: [f32; 4],
    /// `[offset, weight, 0, 0]` linear-tap pairs.
    pub taps: [[f32; 4]; BLUR_TAPS],
}

const _: () = {
    assert!(size_of::<DropShadowBlurUniforms>() == 2096);
    assert!(offset_of!(DropShadowBlurUniforms, config) == 0);
    assert!(offset_of!(DropShadowBlurUniforms, mapping) == 16);
    assert!(offset_of!(DropShadowBlurUniforms, src_info) == 32);
    assert!(offset_of!(DropShadowBlurUniforms, taps) == 48);
};
crate::pod::impl_pod_zeroable!(DropShadowBlurUniforms {
    config: [f32; 4], mapping: [f32; 4], src_info: [f32; 4], taps: [[f32; 4]; BLUR_TAPS],
});

/// GPU uniform block matching `DropShadowCompositeUniforms` in [`COMPOSITE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DropShadowCompositeUniforms {
    /// `[reach_l, reach_t, reach_r, reach_b]` in device pixels.
    pub reach: [f32; 4],
    /// `[content_origin_x, content_origin_y, shadow_count, mode (0=single, 1=accum, 2=final)]`.
    pub origin_meta: [f32; 4],
    /// Per blur slot: `[pad_px, inv_scale_x, inv_scale_y, 0.0]`.
    pub blur_map: [[f32; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
    /// Per blur slot: `[reduced_w, reduced_h, 0.0, 0.0]`.
    pub blur_size: [[f32; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
    /// Per shadow: `[offset_x, offset_y, blur_slot (-1 or 0..3), 0.0]`.
    pub shadow_geo: [[f32; 4]; MAX_DROP_SHADOWS],
    /// Per shadow: premultiplied colour `[r, g, b, a]` in active blend space.
    pub shadow_color: [[f32; 4]; MAX_DROP_SHADOWS],
}

const _: () = {
    assert!(size_of::<DropShadowCompositeUniforms>() == 672);
    assert!(offset_of!(DropShadowCompositeUniforms, reach) == 0);
    assert!(offset_of!(DropShadowCompositeUniforms, origin_meta) == 16);
    assert!(offset_of!(DropShadowCompositeUniforms, blur_map) == 32);
    assert!(offset_of!(DropShadowCompositeUniforms, blur_size) == 96);
    assert!(offset_of!(DropShadowCompositeUniforms, shadow_geo) == 160);
    assert!(offset_of!(DropShadowCompositeUniforms, shadow_color) == 416);
};
crate::pod::impl_pod_zeroable!(DropShadowCompositeUniforms {
    reach: [f32; 4], origin_meta: [f32; 4], blur_map: [[f32; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
    blur_size: [[f32; 4]; MAX_DROP_SHADOW_BLUR_SLOTS], shadow_geo: [[f32; 4]; MAX_DROP_SHADOWS],
    shadow_color: [[f32; 4]; MAX_DROP_SHADOWS],
});

pub(super) struct R8SpareEntry<T> {
    pub(super) dims: [u32; 2],
    pub(super) bytes: u64,
    pub(super) parked_stamp: u64,
    pub(super) value: T,
}

/// Byte-, count-, and idle-frame-bounded spare texture pool using best-fit reuse and LRU/largest eviction.
pub(super) struct R8SparePool<T> {
    entries: Vec<R8SpareEntry<T>>,
    total_bytes: u64,
}

impl<T> Default for R8SparePool<T> {
    fn default() -> Self { Self { entries: Vec::new(), total_bytes: 0 } }
}

impl<T> R8SparePool<T> {
    #[inline] pub(super) fn is_empty(&self) -> bool { self.entries.is_empty() }
    #[cfg(test)] #[inline] pub(super) fn len(&self) -> usize { self.entries.len() }
    #[cfg(test)] #[inline] pub(super) fn total_bytes(&self) -> u64 { self.total_bytes }
    #[inline] pub(super) fn iter(&self) -> std::slice::Iter<'_, R8SpareEntry<T>> { self.entries.iter() }
    #[inline] pub(super) fn clear(&mut self) { self.entries.clear(); self.total_bytes = 0; }
    #[inline] pub(super) fn clear_and_shrink(&mut self) { self.entries = Vec::new(); self.total_bytes = 0; }

    pub(super) fn take_fit(&mut self, want: [u32; 2]) -> Option<T> { self.take_fit_where(want, |_| true) }

    pub(super) fn take_fit_where(&mut self, want: [u32; 2], mut pred: impl FnMut(&T) -> bool) -> Option<T> {
        let (pos, _) = self.entries.iter().enumerate()
            .filter(|(_, e)| r8_dims_fit(e.dims, want) && pred(&e.value))
            .min_by_key(|(_, e)| u64::from(e.dims[0]) * u64::from(e.dims[1]))?;
        let entry = self.entries.swap_remove(pos);
        self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
        Some(entry.value)
    }

    /// Parks `value` if it fits within `max_count` and `max_bytes`, evicting oldest (tie-break largest)
    /// entries as needed. Returns `false` and drops `value` without evicting when `value` alone exceeds `max_bytes`.
    pub(super) fn park(&mut self, dims: [u32; 2], bytes: u64, stamp: u64, max_count: usize, max_bytes: u64, value: T) -> bool {
        if max_count == 0 || bytes > max_bytes || dims[0] == 0 || dims[1] == 0 { return false; }
        while self.entries.len() >= max_count || self.total_bytes.saturating_add(bytes) > max_bytes {
            let Some((victim, _)) = self.entries.iter().enumerate()
                .min_by_key(|(_, e)| (e.parked_stamp, Reverse(e.bytes)))
            else { return false; };
            let old = self.entries.swap_remove(victim);
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        self.entries.push(R8SpareEntry { dims, bytes, parked_stamp: stamp, value });
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        true
    }

    /// Drops entries untouched for at least `idle_frames` frames, returning the number dropped.
    pub(super) fn expire_idle(&mut self, stamp: u64, idle_frames: u64) -> usize {
        let before = self.entries.len();
        let mut total = self.total_bytes;
        self.entries.retain(|e| {
            let keep = stamp.saturating_sub(e.parked_stamp) < idle_frames;
            if !keep { total = total.saturating_sub(e.bytes); }
            keep
        });
        self.total_bytes = total;
        before - self.entries.len()
    }
}

#[derive(Clone, Copy)]
pub(super) struct StagedAccumBatch {
    pub(super) comp_uniform_idx: usize,
    pub(super) cache_indices: [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS],
}

pub(super) struct StagedAccum {
    pub(super) used: [f32; 2],
    pub(super) batches: Range<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct StagedBlurPass {
    pub(super) cache_idx: usize,
    pub(super) layer_index: usize,
    pub(super) direct: bool,
    pub(super) used: [f32; 2],
    pub(super) uniform_indices: [usize; 3],
}

pub(super) struct StagedActive {
    pub(super) layer_index: usize,
    pub(super) comp_uniform_idx: usize,
    pub(super) distinct_count: usize,
    pub(super) blur_cache_indices: [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS],
    pub(super) blur_passes: Range<usize>,
    pub(super) accum: Option<StagedAccum>,
}

/// Reusable per-frame staging buffers for `Renderer::prepare_drop_shadows` (cleared each frame
/// preserving capacity, and shrunk to `0 B` in `DropShadowState::release_targets`).
#[derive(Default)]
struct DropShadowScratch {
    comp_uniforms: Vec<DropShadowCompositeUniforms>,
    blur_uniforms: Vec<DropShadowBlurUniforms>,
    staged: Vec<StagedActive>,
    blur_passes: Vec<StagedBlurPass>,
    accum_batches: Vec<StagedAccumBatch>,
    bounds_stack: Vec<ChildScopeBounds>,
    blur_jobs_pool: Vec<Vec<gpu::PendingBlurJob>>,
}

#[inline]
fn take_pooled_blur_jobs(pool: &mut Vec<Vec<gpu::PendingBlurJob>>, len: usize) -> Vec<gpu::PendingBlurJob> {
    if len == 0 { return Vec::new(); }
    match pool.pop() {
        Some(mut v) => { v.clear(); v.reserve(len); v }
        None => Vec::with_capacity(len),
    }
}

#[cfg(test)]
#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(size_of::<T>()) }

impl DropShadowScratch {
    #[inline]
    fn begin_frame(&mut self) {
        self.comp_uniforms.clear(); self.blur_uniforms.clear(); self.staged.clear();
        self.blur_passes.clear(); self.accum_batches.clear(); self.bounds_stack.clear();
    }

    #[inline]
    fn recycle_blur_jobs(&mut self, mut jobs: Vec<gpu::PendingBlurJob>) {
        jobs.clear();
        if jobs.capacity() > 0 && self.blur_jobs_pool.len() < MAX_BLUR_JOBS_POOL { self.blur_jobs_pool.push(jobs); }
    }

    #[inline]
    fn clear_and_shrink(&mut self) { *self = Self::default(); }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        let jobs_inner: usize = self.blur_jobs_pool.iter().map(vec_cap_bytes).sum();
        vec_cap_bytes(&self.comp_uniforms) + vec_cap_bytes(&self.blur_uniforms)
            + vec_cap_bytes(&self.staged) + vec_cap_bytes(&self.blur_passes)
            + vec_cap_bytes(&self.accum_batches) + vec_cap_bytes(&self.bounds_stack)
            + vec_cap_bytes(&self.blur_jobs_pool) + jobs_inner
    }
}

/// Pushes 2 (direct) or 3 (prefilter + separable) blur uniform blocks for one cache miss.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_blur_pass_uniforms(
    blur_uniforms: &mut Vec<DropShadowBlurUniforms>,
    sigma: f32,
    pad: f32,
    padded: [f32; 2],
    reduced: [f32; 2],
    scale: [f32; 2],
    src_info: [f32; 4],
    additive: bool,
) -> (bool, [usize; 3]) {
    let direct = reduced == padded;
    let add_f = if additive { 1.0 } else { 0.0 };
    let push_gauss = |dst: &mut Vec<DropShadowBlurUniforms>, sig: f32, extent: [f32; 2], mode: f32| {
        let mut u = build_gaussian_uniforms(sig);
        u.config = [extent[0], extent[1], mode, u.config[3]];
        u.mapping = [1.0, 1.0, pad, add_f];
        u.src_info = src_info;
        let idx = dst.len();
        dst.push(u);
        idx
    };
    if direct {
        let idx0 = push_gauss(blur_uniforms, sigma, padded, 3.0);
        let idx1 = push_gauss(blur_uniforms, sigma, padded, 1.0);
        (true, [idx0, idx1, 0])
    } else {
        let idx0 = blur_uniforms.len();
        blur_uniforms.push(DropShadowBlurUniforms {
            config: [reduced[0], reduced[1], 2.0, 0.0],
            mapping: [scale[0], scale[1], pad, add_f],
            src_info,
            taps: [[0.0; 4]; BLUR_TAPS],
        });
        let sig_x = (sigma * sigma - (scale[0] * scale[0] - 1.0) * 0.25).max(1e-6).sqrt() / scale[0];
        let sig_y = (sigma * sigma - (scale[1] * scale[1] - 1.0) * 0.25).max(1e-6).sqrt() / scale[1];
        let idx1 = push_gauss(blur_uniforms, sig_x, reduced, 0.0);
        let idx2 = push_gauss(blur_uniforms, sig_y, reduced, 1.0);
        (false, [idx0, idx1, idx2])
    }
}

/// Builds the final composite uniform block (and painter-order accumulation batches when
/// `distinct_count > MAX_DROP_SHADOW_BLUR_SLOTS`) so every distinct sigma blurs at its exact radius.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_composite_plan(
    draw: &LayerDropShadowDraw, rect: [f32; 4], content_origin: [f32; 2], max_dim: u32,
    distinct_count: usize, shadow_map: &[i8; MAX_DROP_SHADOWS],
    all_blur_map: &[[f32; 4]; MAX_DROP_SHADOWS], all_blur_size: &[[f32; 4]; MAX_DROP_SHADOWS],
    all_cache_indices: &[Option<usize>; MAX_DROP_SHADOWS],
    comp_uniforms: &mut Vec<DropShadowCompositeUniforms>,
    accum_batches: &mut Vec<StagedAccumBatch>,
) -> Option<(DropShadowCompositeUniforms, [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS], Option<StagedAccum>)> {
    if !content_origin[0].is_finite() || !content_origin[1].is_finite() { return None; }
    if distinct_count <= MAX_DROP_SHADOW_BLUR_SLOTS {
        let mut u_comp = DropShadowCompositeUniforms {
            reach: draw.reach_px,
            origin_meta: [content_origin[0], content_origin[1], draw.count as f32, 0.0],
            blur_map: std::array::from_fn(|s| all_blur_map[s]),
            blur_size: std::array::from_fn(|s| all_blur_size[s]),
            ..Zeroable::zeroed()
        };
        for (k, sh) in draw.entries().iter().enumerate() {
            u_comp.shadow_geo[k] = [sh.offset_px[0], sh.offset_px[1], shadow_map[k] as f32, 0.0];
            u_comp.shadow_color[k] = sh.color;
        }
        return Some((u_comp, std::array::from_fn(|s| all_cache_indices[s]), None));
    }
    if max_dim == 0 || !rect.iter().all(|v| v.is_finite()) || !draw.reach_px.iter().all(|v| v.is_finite()) {
        return None;
    }
    let acc_lo = [(rect[0] - draw.reach_px[0] - 1.0).floor(), (rect[1] - draw.reach_px[1] - 1.0).floor()];
    let acc_hi = [(rect[0] + rect[2] + draw.reach_px[2] + 1.0).ceil(), (rect[1] + rect[3] + draw.reach_px[3] + 1.0).ceil()];
    if !(acc_lo[0].is_finite() && acc_lo[1].is_finite() && acc_hi[0].is_finite() && acc_hi[1].is_finite()) { return None; }
    let acc_span = [(acc_hi[0] - acc_lo[0]).max(1.0), (acc_hi[1] - acc_lo[1]).max(1.0)];
    if !(acc_span[0].is_finite() && acc_span[1].is_finite()) { return None; }
    let acc_used = acc_span;
    checked_bucket_r8(acc_used, max_dim)?;
    let acc_scale = [acc_span[0] / acc_used[0], acc_span[1] / acc_used[1]];
    if !(acc_scale[0].is_finite() && acc_scale[1].is_finite() && acc_scale[0] > 0.0 && acc_scale[1] > 0.0) { return None; }
    let batch_start = accum_batches.len();
    let entries = draw.entries();
    let mut idx = 0usize;
    while idx < entries.len() {
        let (mut batch_slots, mut batch_cache, mut batch_distinct) = ([None::<usize>; MAX_DROP_SHADOW_BLUR_SLOTS], [None::<usize>; MAX_DROP_SHADOW_BLUR_SLOTS], 0usize);
        let mut u_batch = DropShadowCompositeUniforms {
            reach: draw.reach_px,
            origin_meta: [content_origin[0], content_origin[1], 0.0, 1.0],
            ..Zeroable::zeroed()
        };
        u_batch.blur_size[0][2] = acc_lo[0]; u_batch.blur_size[0][3] = acc_lo[1];
        u_batch.blur_size[1][2] = acc_scale[0]; u_batch.blur_size[1][3] = acc_scale[1];
        let mut batch_count = 0usize;
        while idx < entries.len() {
            let (sh, gs) = (entries[idx], shadow_map[idx]);
            let local_slot = if gs < 0 { -1i8 } else {
                let gs_u = gs as usize;
                if let Some(pos) = (0..batch_distinct).find(|&s| batch_slots[s] == Some(gs_u)) {
                    pos as i8
                } else if batch_distinct < MAX_DROP_SHADOW_BLUR_SLOTS {
                    let pos = batch_distinct;
                    batch_slots[pos] = Some(gs_u); batch_cache[pos] = all_cache_indices[gs_u];
                    u_batch.blur_map[pos] = all_blur_map[gs_u];
                    u_batch.blur_size[pos][0] = all_blur_size[gs_u][0]; u_batch.blur_size[pos][1] = all_blur_size[gs_u][1];
                    batch_distinct += 1;
                    pos as i8
                } else { break; }
            };
            u_batch.shadow_geo[batch_count] = [sh.offset_px[0], sh.offset_px[1], local_slot as f32, 0.0];
            u_batch.shadow_color[batch_count] = sh.color;
            batch_count += 1; idx += 1;
        }
        u_batch.origin_meta[2] = batch_count as f32;
        let batch_u_idx = comp_uniforms.len();
        comp_uniforms.push(u_batch);
        accum_batches.push(StagedAccumBatch { comp_uniform_idx: batch_u_idx, cache_indices: batch_cache });
    }
    let mut u_final = DropShadowCompositeUniforms {
        reach: draw.reach_px,
        origin_meta: [content_origin[0], content_origin[1], 0.0, 2.0],
        ..Zeroable::zeroed()
    };
    u_final.blur_map[0] = [acc_lo[0], acc_lo[1], 1.0 / acc_scale[0], 1.0 / acc_scale[1]];
    u_final.blur_size[0] = [acc_used[0], acc_used[1], 0.0, 0.0];
    Some((u_final, [None; MAX_DROP_SHADOW_BLUR_SLOTS], Some(StagedAccum { used: acc_used, batches: batch_start..accum_batches.len() })))
}

#[inline]
fn union_non_empty(dst: &mut [f32; 4], has: &mut bool, b: [f32; 4]) {
    if !b.iter().all(|v| v.is_finite()) || b[2] <= b[0] || b[3] <= b[1] { return; }
    if *has { crate::layers::union(dst, b); } else { *dst = b; *has = true; }
}

pub(super) struct ChildScopeBounds {
    bounds: [f32; 4], has_bounds: bool, clip: [f32; 4], grow: f32,
    reach: [f32; 4], turn: Option<crate::LayerTransform>, hidden: bool,
}

/// Computes un-snapped content bounds `[x0, y0, x1, y1]` for drop-shadow layer `layer_index`,
/// recursively expanding nested child layers by their blur, motion-blur, and drop-shadow halo
/// reach so parent capture/blur targets never crop nested drop shadows while remaining exact
/// under uniform integer and fractional pans.
pub(super) fn compute_content_bounds(
    plan: &[crate::layers::Layer], pending_drop_shadows: &[LayerDropShadowDraw],
    layer_index: usize, draw: &LayerDropShadowDraw, instances: &[crate::Instance],
    stack: &mut Vec<ChildScopeBounds>,
) -> [f32; 4] {
    let l = plan[layer_index];
    let start = (l.begin as usize).saturating_add(1);
    let end = (l.end as usize).min(instances.len());
    let mut raw = [draw.box_rect[0], draw.box_rect[1], draw.box_rect[0] + draw.box_rect[2], draw.box_rect[1] + draw.box_rect[3]];
    let mut raw_has = raw.iter().all(|v| v.is_finite()) && raw[2] > raw[0] && raw[3] > raw[1];
    if start >= end { return raw; }
    stack.clear();
    let mut plan_cursor = layer_index + 1;
    for (off, inst) in instances[start..end].iter().enumerate() {
        match inst.kind() {
            Some(crate::Kind::Layer) => {
                let idx = (start + off) as u32;
                while plan_cursor < plan.len() && plan[plan_cursor].begin < idx {
                    plan_cursor += 1;
                }
                let cl = plan.get(plan_cursor).filter(|c| c.begin == idx).copied();
                if cl.is_some() {
                    plan_cursor += 1;
                }
                let parent_hidden = stack.last().is_some_and(|s| s.hidden);
                let mut bounds = [inst.rect[0], inst.rect[1], inst.rect[0] + inst.rect[2], inst.rect[1] + inst.rect[3]];
                let mut has_bounds = bounds.iter().all(|v| v.is_finite()) && bounds[2] > bounds[0] && bounds[3] > bounds[1];
                let (clip, grow, reach, turn, hidden) = if let Some(cl) = cl {
                    if let Some(ds_i) = cl.drop_shadow
                        && let Some(cd) = pending_drop_shadows.get(ds_i)
                    {
                        union_non_empty(
                            &mut bounds,
                            &mut has_bounds,
                            [
                                cd.box_rect[0],
                                cd.box_rect[1],
                                cd.box_rect[0] + cd.box_rect[2],
                                cd.box_rect[1] + cd.box_rect[3],
                            ],
                        );
                    }
                    let grow = (3.0 * cl.blur).ceil();
                    let rx = cl.motion_blur_reach[0].ceil();
                    let ry = cl.motion_blur_reach[1].ceil();
                    let [dsl, dst, dsr, dsb] = cl.drop_shadow_reach.map(f32::ceil);
                    let empty_clip = !cl.clip.iter().all(|v| v.is_finite()) || !(cl.clip[2] > cl.clip[0] && cl.clip[3] > cl.clip[1]);
                    let hidden = parent_hidden
                        || cl.opacity == 0.0
                        || empty_clip
                        || cl.turn.is_some_and(crate::LayerTransform::is_singular);
                    (cl.clip, grow, [rx + dsl, ry + dst, rx + dsr, ry + dsb], cl.turn, hidden)
                } else {
                    let turn = inst.layer_transform();
                    let empty_clip = !inst.clip.iter().all(|v| v.is_finite()) || !(inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1]);
                    let hidden = parent_hidden
                        || inst.fill[3] <= 0.0
                        || empty_clip
                        || turn.is_some_and(crate::LayerTransform::is_singular);
                    (inst.clip, 0.0, [0.0; 4], turn, hidden)
                };
                stack.push(ChildScopeBounds { bounds, has_bounds, clip, grow, reach, turn, hidden });
            }
            Some(crate::Kind::LayerEnd) => {
                let Some(scope) = stack.pop() else { continue };
                if scope.hidden || !scope.has_bounds {
                    continue;
                }
                if !scope.grow.is_finite() || !scope.reach.iter().all(|v| v.is_finite()) || !scope.clip.iter().all(|v| v.is_finite()) {
                    continue;
                }
                let mut b = [scope.bounds[0] - scope.grow, scope.bounds[1] - scope.grow, scope.bounds[2] + scope.grow, scope.bounds[3] + scope.grow];
                if !b.iter().all(|v| v.is_finite()) { continue; }
                let [rl, rt, rr, rb] = scope.reach;
                if scope.turn.is_none() {
                    b = [
                        b[0].max(scope.clip[0] - scope.grow - rr),
                        b[1].max(scope.clip[1] - scope.grow - rb),
                        b[2].min(scope.clip[2] + scope.grow + rl),
                        b[3].min(scope.clip[3] + scope.grow + rt),
                    ];
                }
                if !(b[2] > b[0] && b[3] > b[1]) {
                    continue;
                }
                if let Some(lt) = scope.turn {
                    b = lt.forward_bounds(b);
                }
                if b[2] > b[0] && b[3] > b[1] && (rl > 0.0 || rt > 0.0 || rr > 0.0 || rb > 0.0) {
                    b = [b[0] - rl, b[1] - rt, b[2] + rr, b[3] + rb];
                }
                if let Some(parent) = stack.last_mut() {
                    union_non_empty(&mut parent.bounds, &mut parent.has_bounds, b);
                } else {
                    union_non_empty(&mut raw, &mut raw_has, b);
                }
            }
            _ => {
                if stack.last().is_some_and(|s| s.hidden)
                    || !inst.rect.iter().all(|v| v.is_finite())
                    || !inst.clip.iter().all(|v| v.is_finite())
                    || !inst.params[..3].iter().all(|v| v.is_finite())
                    || (inst.uv[2] < 0.0 && !inst.uv.iter().all(|v| v.is_finite()))
                {
                    continue;
                }
                let (x0, y0, x1, y1) = inst.layer_bounds_non_scope();
                if let Some(top) = stack.last_mut() {
                    union_non_empty(&mut top.bounds, &mut top.has_bounds, [x0, y0, x1, y1]);
                } else {
                    union_non_empty(&mut raw, &mut raw_has, [x0, y0, x1, y1]);
                }
            }
        }
    }
    raw
}