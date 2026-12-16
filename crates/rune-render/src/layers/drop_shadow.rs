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
mod wgsl;

use std::hash::Hasher;
use std::mem::{offset_of, size_of};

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

#[inline]
fn clean_f32(v: f32) -> f32 {
    if v.is_finite() {
        if v == 0.0 { 0.0 } else { v }
    } else {
        0.0
    }
}

#[inline]
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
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
    fn default() -> Self {
        Self {
            offset_px: [0.0; 2],
            sigma_px: 0.0,
            color: [0.0; 4],
        }
    }
}

impl DropShadowEntry {
    #[inline]
    pub fn sanitized(self) -> Option<Self> {
        let color = self.color.map(clean_f32);
        if color[3] <= 0.0 {
            return None;
        }
        let offset_px = self.offset_px.map(clean_f32);
        let sigma_px = if self.sigma_px.is_finite() && self.sigma_px > 0.0 {
            self.sigma_px.min(MAX_DROP_SHADOW_SIGMA)
        } else {
            0.0
        };
        Some(Self { offset_px, sigma_px, color })
    }
}

/// Hashes translation-invariant shadow state (`box_size`, active entries, outward `reach_px`).
/// Absolute `box_rect[0..2]` lives on `marker.rect` (hashed relative to enclosing origins by
/// `Instance::hash_relative`), keeping `state_hash` and `marker.uv` invariant under uniform pan.
fn hash_drop_shadow_state(
    box_size: [f32; 2],
    count: u8,
    shadows: &[DropShadowEntry; MAX_DROP_SHADOWS],
    reach_px: [f32; 4],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in box_size {
        h.write_u32(canon_bits(v));
    }
    h.write_u8(count);
    for sh in &shadows[..usize::from(count).min(MAX_DROP_SHADOWS)] {
        for v in sh.offset_px {
            h.write_u32(canon_bits(v));
        }
        h.write_u32(canon_bits(sh.sigma_px));
        for v in sh.color {
            h.write_u32(canon_bits(v));
        }
    }
    for v in reach_px {
        h.write_u32(canon_bits(v));
    }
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
        Some(Self {
            layer_instance,
            box_rect,
            count: count_u8,
            shadows,
            reach_px,
            state_hash,
        })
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
            for v in sh.offset_px {
                h.write_u32(canon_bits(v));
            }
            h.write_u32(canon_bits(sh.sigma_px));
            for v in sh.color {
                h.write_u32(canon_bits(v));
            }
        }
        for v in self.reach_px {
            h.write_u32(canon_bits(v));
        }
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

pub(super) struct StagedAccumBatch {
    pub(super) comp_uniform_idx: usize,
    pub(super) cache_indices: [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS],
}

pub(super) struct StagedAccum {
    pub(super) used: [f32; 2],
    pub(super) batches: Vec<StagedAccumBatch>,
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
    if direct {
        let mut uh = build_gaussian_uniforms(sigma);
        uh.config = [padded[0], padded[1], 3.0, uh.config[3]];
        uh.mapping = [1.0, 1.0, pad, add_f];
        uh.src_info = src_info;
        let idx0 = blur_uniforms.len();
        blur_uniforms.push(uh);

        let mut uv = build_gaussian_uniforms(sigma);
        uv.config = [padded[0], padded[1], 1.0, uv.config[3]];
        uv.mapping = [1.0, 1.0, pad, add_f];
        uv.src_info = src_info;
        let idx1 = blur_uniforms.len();
        blur_uniforms.push(uv);
        (true, [idx0, idx1, 0])
    } else {
        let u0 = DropShadowBlurUniforms {
            config: [reduced[0], reduced[1], 2.0, 0.0],
            mapping: [scale[0], scale[1], pad, add_f],
            src_info,
            taps: [[0.0; 4]; BLUR_TAPS],
        };
        let idx0 = blur_uniforms.len();
        blur_uniforms.push(u0);

        let var_x = (scale[0] * scale[0] - 1.0) * 0.25;
        let sig_x = (sigma * sigma - var_x).max(1e-6).sqrt() / scale[0];
        let mut u1 = build_gaussian_uniforms(sig_x);
        u1.config = [reduced[0], reduced[1], 0.0, u1.config[3]];
        u1.mapping = [1.0, 1.0, pad, add_f];
        u1.src_info = src_info;
        let idx1 = blur_uniforms.len();
        blur_uniforms.push(u1);

        let var_y = (scale[1] * scale[1] - 1.0) * 0.25;
        let sig_y = (sigma * sigma - var_y).max(1e-6).sqrt() / scale[1];
        let mut u2 = build_gaussian_uniforms(sig_y);
        u2.config = [reduced[0], reduced[1], 1.0, u2.config[3]];
        u2.mapping = [1.0, 1.0, pad, add_f];
        u2.src_info = src_info;
        let idx2 = blur_uniforms.len();
        blur_uniforms.push(u2);
        (false, [idx0, idx1, idx2])
    }
}

/// Builds the final composite uniform block (and painter-order accumulation batches when
/// `distinct_count > MAX_DROP_SHADOW_BLUR_SLOTS`) so every distinct sigma blurs at its exact radius.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_composite_plan(
    draw: &LayerDropShadowDraw,
    rect: [f32; 4],
    content_origin: [f32; 2],
    max_dim: u32,
    distinct_count: usize,
    shadow_map: &[i8; MAX_DROP_SHADOWS],
    all_blur_map: &[[f32; 4]; MAX_DROP_SHADOWS],
    all_blur_size: &[[f32; 4]; MAX_DROP_SHADOWS],
    all_cache_indices: &[Option<usize>; MAX_DROP_SHADOWS],
    comp_uniforms: &mut Vec<DropShadowCompositeUniforms>,
) -> (DropShadowCompositeUniforms, [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS], Option<StagedAccum>) {
    if distinct_count <= MAX_DROP_SHADOW_BLUR_SLOTS {
        let mut u_comp = DropShadowCompositeUniforms {
            reach: draw.reach_px,
            origin_meta: [content_origin[0], content_origin[1], draw.count as f32, 0.0],
            blur_map: std::array::from_fn(|s| all_blur_map[s]),
            blur_size: std::array::from_fn(|s| all_blur_size[s]),
            shadow_geo: [[0.0; 4]; MAX_DROP_SHADOWS],
            shadow_color: [[0.0; 4]; MAX_DROP_SHADOWS],
        };
        for (k, sh) in draw.entries().iter().enumerate() {
            u_comp.shadow_geo[k] = [sh.offset_px[0], sh.offset_px[1], shadow_map[k] as f32, 0.0];
            u_comp.shadow_color[k] = sh.color;
        }
        return (u_comp, std::array::from_fn(|s| all_cache_indices[s]), None);
    }

    let acc_lo = [(rect[0] - draw.reach_px[0] - 1.0).floor(), (rect[1] - draw.reach_px[1] - 1.0).floor()];
    let acc_hi = [(rect[0] + rect[2] + draw.reach_px[2] + 1.0).ceil(), (rect[1] + rect[3] + draw.reach_px[3] + 1.0).ceil()];
    let acc_span = [(acc_hi[0] - acc_lo[0]).max(1.0), (acc_hi[1] - acc_lo[1]).max(1.0)];
    let acc_used = [acc_span[0].min(max_dim as f32), acc_span[1].min(max_dim as f32)];
    let acc_scale = [acc_span[0] / acc_used[0], acc_span[1] / acc_used[1]];
    let mut batches = Vec::new();
    let entries = draw.entries();
    let mut idx = 0usize;
    while idx < entries.len() {
        let mut batch_slots = [None::<usize>; MAX_DROP_SHADOW_BLUR_SLOTS];
        let mut batch_cache = [None::<usize>; MAX_DROP_SHADOW_BLUR_SLOTS];
        let mut batch_distinct = 0usize;
        let mut u_batch = DropShadowCompositeUniforms {
            reach: draw.reach_px,
            origin_meta: [content_origin[0], content_origin[1], 0.0, 1.0],
            blur_map: [[0.0; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
            blur_size: [[0.0; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
            shadow_geo: [[0.0; 4]; MAX_DROP_SHADOWS],
            shadow_color: [[0.0; 4]; MAX_DROP_SHADOWS],
        };
        u_batch.blur_size[0][2] = acc_lo[0];
        u_batch.blur_size[0][3] = acc_lo[1];
        u_batch.blur_size[1][2] = acc_scale[0];
        u_batch.blur_size[1][3] = acc_scale[1];
        let mut batch_count = 0usize;
        while idx < entries.len() {
            let sh = entries[idx];
            let gs = shadow_map[idx];
            let local_slot = if gs < 0 {
                -1i8
            } else {
                let gs_u = gs as usize;
                if let Some(pos) = (0..batch_distinct).find(|&s| batch_slots[s] == Some(gs_u)) {
                    pos as i8
                } else if batch_distinct < MAX_DROP_SHADOW_BLUR_SLOTS {
                    let pos = batch_distinct;
                    batch_slots[pos] = Some(gs_u);
                    batch_cache[pos] = all_cache_indices[gs_u];
                    u_batch.blur_map[pos] = all_blur_map[gs_u];
                    u_batch.blur_size[pos][0] = all_blur_size[gs_u][0];
                    u_batch.blur_size[pos][1] = all_blur_size[gs_u][1];
                    batch_distinct += 1;
                    pos as i8
                } else {
                    break;
                }
            };
            u_batch.shadow_geo[batch_count] = [sh.offset_px[0], sh.offset_px[1], local_slot as f32, 0.0];
            u_batch.shadow_color[batch_count] = sh.color;
            batch_count += 1;
            idx += 1;
        }
        u_batch.origin_meta[2] = batch_count as f32;
        let batch_u_idx = comp_uniforms.len();
        comp_uniforms.push(u_batch);
        batches.push(StagedAccumBatch { comp_uniform_idx: batch_u_idx, cache_indices: batch_cache });
    }
    let mut u_final = DropShadowCompositeUniforms {
        reach: draw.reach_px,
        origin_meta: [content_origin[0], content_origin[1], 0.0, 2.0],
        blur_map: [[0.0; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
        blur_size: [[0.0; 4]; MAX_DROP_SHADOW_BLUR_SLOTS],
        shadow_geo: [[0.0; 4]; MAX_DROP_SHADOWS],
        shadow_color: [[0.0; 4]; MAX_DROP_SHADOWS],
    };
    u_final.blur_map[0] = [acc_lo[0], acc_lo[1], 1.0 / acc_scale[0], 1.0 / acc_scale[1]];
    u_final.blur_size[0] = [acc_used[0], acc_used[1], 0.0, 0.0];
    (u_final, [None; MAX_DROP_SHADOW_BLUR_SLOTS], Some(StagedAccum { used: acc_used, batches }))
}

#[inline]
fn union_non_empty(dst: &mut [f32; 4], has: &mut bool, b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] {
        return;
    }
    if *has {
        crate::layers::union(dst, b);
    } else {
        *dst = b;
        *has = true;
    }
}

struct ChildScopeBounds {
    bounds: [f32; 4],
    has_bounds: bool,
    clip: [f32; 4],
    grow: f32,
    reach: [f32; 4],
    turn: Option<crate::LayerTransform>,
    hidden: bool,
}

/// Computes un-snapped content bounds `[x0, y0, x1, y1]` for drop-shadow layer `layer_index`,
/// recursively expanding nested child layers by their blur, motion-blur, and drop-shadow halo
/// reach so parent capture/blur targets never crop nested drop shadows while remaining exact
/// under uniform integer and fractional pans.
pub(super) fn compute_content_bounds(
    plan: &[crate::layers::Layer],
    pending_drop_shadows: &[LayerDropShadowDraw],
    layer_index: usize,
    draw: &LayerDropShadowDraw,
    instances: &[crate::Instance],
) -> [f32; 4] {
    let l = plan[layer_index];
    let start = (l.begin as usize).saturating_add(1);
    let end = (l.end as usize).min(instances.len());
    let mut raw = [
        draw.box_rect[0],
        draw.box_rect[1],
        draw.box_rect[0] + draw.box_rect[2],
        draw.box_rect[1] + draw.box_rect[3],
    ];
    let mut raw_has = raw[2] > raw[0] && raw[3] > raw[1];
    if start >= end {
        return raw;
    }
    let mut stack: Vec<ChildScopeBounds> = Vec::new();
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
                let mut bounds = [
                    inst.rect[0],
                    inst.rect[1],
                    inst.rect[0] + inst.rect[2],
                    inst.rect[1] + inst.rect[3],
                ];
                let mut has_bounds = bounds[2] > bounds[0] && bounds[3] > bounds[1];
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
                    let empty_clip = !(cl.clip[2] > cl.clip[0] && cl.clip[3] > cl.clip[1]);
                    let hidden = parent_hidden
                        || cl.opacity == 0.0
                        || empty_clip
                        || cl.turn.is_some_and(crate::LayerTransform::is_singular);
                    (cl.clip, grow, [rx + dsl, ry + dst, rx + dsr, ry + dsb], cl.turn, hidden)
                } else {
                    let turn = inst.layer_transform();
                    let empty_clip = !(inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1]);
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
                let mut b = [
                    scope.bounds[0] - scope.grow,
                    scope.bounds[1] - scope.grow,
                    scope.bounds[2] + scope.grow,
                    scope.bounds[3] + scope.grow,
                ];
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
                if stack.last().is_some_and(|s| s.hidden) {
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