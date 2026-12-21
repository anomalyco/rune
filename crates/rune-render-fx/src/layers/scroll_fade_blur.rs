//! Lazy GPU progressive separable Gaussian blur for scroll-viewport edge fades
//! (`ScrollFade::blur`).
//!
//! Runs on strip-sized offscreen targets (at most two strips per 1D viewport) without touching
//! `shader.wgsl` (so precompiled Metal `.metallib` and DX12 `.dxbc` uber blobs remain fresh).
//! Each active strip captures only its scrolled content in Pass 0, runs a 1D per-row/column
//! progressive Gaussian along the fade axis in Pass 1 (`sigma(d) = sigma_edge * d²`), and fuses
//! the orthogonal 1D progressive Gaussian with `clip_alpha_stops` in the main composite pass so
//! zero-alpha stop zones stay clear and translucent viewport backgrounds are never smeared.

use std::hash::Hasher;
use std::mem::{offset_of, size_of};
use std::sync::Arc;

pub mod encode;
pub mod gpu;
pub mod pipelines;
mod wgsl;

pub use gpu::ScrollFadeBlurState;
pub use pipelines::{ScrollFadeBlurPipelines, pass1_bind_entries, pass2_bind_entries};
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub use pipelines::{scroll_fade_blur_composite_abi_hash, scroll_fade_blur_pass1_abi_hash};
pub(crate) use pipelines::{compile_composite_wgsl_now, compile_pass1_wgsl_now};
pub use wgsl::{composite_source, pass1_source};

pub use rune_paint::effects_pod::{
    LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, MIN_SCROLL_FADE_BLUR_PX,
    ScrollFadeBlurEdge, ScrollFadeExemptRange,
};

/// Geometry for one active blurred strip in window device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripGeometry {
    /// Edge index (`0` left, `1` top, `2` right, `3` bottom).
    pub edge: usize,
    /// Exact integer-aligned visual composite rect `[x0, y0, x1, y1]` (disjoint from interior
    /// and all other strips).
    pub vis_rect: [f32; 4],
    /// Exact integer-aligned Pass 1 intermediate rect `[x0, y0, x1, y1]` (`== vis_rect` for 1D).
    pub tmp_rect: [f32; 4],
    /// Exact integer-aligned Pass 0 source capture rect `[x0, y0, x1, y1]` (strip + inward margin,
    /// clamped to the viewport).
    pub cap_rect: [f32; 4],
    /// Configured active strip width in device pixels (where `d` runs `0..=1`).
    pub strip_width_px: f32,
    /// Effective edge Gaussian sigma in device pixels (`sigma_pt * scale * strength`).
    pub sigma_edge_px: f32,
    /// `[edge_origin_x, edge_origin_y, inward_dir_x, inward_dir_y]`.
    pub edge_dir: [f32; 4],
}

impl StripGeometry {
    /// Uniform block for Pass 1 (1D fade-axis blur: `src` -> `tmp`).
    pub fn pass1_uniforms(&self, clip_rect: [f32; 4]) -> ScrollFadeBlurUniforms {
        let lo_x = (clip_rect[0].max(self.cap_rect[0]) - self.cap_rect[0] + 0.5).max(0.5);
        let lo_y = (clip_rect[1].max(self.cap_rect[1]) - self.cap_rect[1] + 0.5).max(0.5);
        let cap_w = (self.cap_rect[2] - self.cap_rect[0]).max(1.0);
        let cap_h = (self.cap_rect[3] - self.cap_rect[1]).max(1.0);
        let hi_x = (clip_rect[2].min(self.cap_rect[2]) - self.cap_rect[0] - 0.5).min(cap_w - 0.5).max(lo_x);
        let hi_y = (clip_rect[3].min(self.cap_rect[3]) - self.cap_rect[1] - 0.5).min(cap_h - 0.5).max(lo_y);
        let fade_axis = [self.edge_dir[2].abs(), self.edge_dir[3].abs()];
        ScrollFadeBlurUniforms {
            edge_dir: self.edge_dir,
            curve_origin: [self.strip_width_px, self.sigma_edge_px, self.cap_rect[0], self.cap_rect[1]],
            valid_bounds: [lo_x, lo_y, hi_x, hi_y],
            pass_axis: [self.tmp_rect[0], self.tmp_rect[1], fade_axis[0], fade_axis[1]],
        }
    }

    /// Uniform block for Pass 2 (1D cross-axis blur + alpha fade composite: `tmp` -> destination).
    pub fn pass2_uniforms(&self, clip_rect: [f32; 4]) -> ScrollFadeBlurUniforms {
        let lo_x = (clip_rect[0].max(self.tmp_rect[0]) - self.tmp_rect[0] + 0.5).max(0.5);
        let lo_y = (clip_rect[1].max(self.tmp_rect[1]) - self.tmp_rect[1] + 0.5).max(0.5);
        let tmp_w = (self.tmp_rect[2] - self.tmp_rect[0]).max(1.0);
        let tmp_h = (self.tmp_rect[3] - self.tmp_rect[1]).max(1.0);
        let hi_x = (clip_rect[2].min(self.tmp_rect[2]) - self.tmp_rect[0] - 0.5).min(tmp_w - 0.5).max(lo_x);
        let hi_y = (clip_rect[3].min(self.tmp_rect[3]) - self.tmp_rect[1] - 0.5).min(tmp_h - 0.5).max(lo_y);
        let cross_axis = [self.edge_dir[3].abs(), self.edge_dir[2].abs()];
        ScrollFadeBlurUniforms {
            edge_dir: self.edge_dir,
            curve_origin: [self.strip_width_px, self.sigma_edge_px, self.tmp_rect[0], self.tmp_rect[1]],
            valid_bounds: [lo_x, lo_y, hi_x, hi_y],
            pass_axis: [0.0, 0.0, cross_axis[0], cross_axis[1]],
        }
    }
}

/// Disjoint integer-aligned partition of a viewport into active blurred strips and an unblurred
/// interior drawn directly into the enclosing pass.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StripLayout {
    /// Active strip geometries indexed by edge `[left, top, right, bottom]`.
    pub strips: [Option<StripGeometry>; 4],
    /// Unblurred interior rect `[x0, y0, x1, y1]` drawn directly with hardware scissor, or `None`
    /// when the strips cover the entire viewport.
    pub interior: Option<[f32; 4]>,
    /// Integer-aligned viewport outer bounds `[vx0, vy0, vx1, vy1]`.
    pub viewport_bounds: [f32; 4],
}

impl StripLayout {
    /// Computes the disjoint integer-aligned strip + interior partition for `draw`.
    #[inline]
    pub fn from_draw(draw: &LayerScrollFadeBlurDraw) -> Self {
        compute_strip_layout(draw.clip_rect, draw.edges)
    }

    /// Number of active blurred strips (`0..=4`; at most `2` for any 1D viewport).
    #[inline]
    pub fn active_count(&self) -> usize {
        self.strips.iter().filter(|s| s.is_some()).count()
    }
}

/// Computes the exact disjoint integer-aligned strip + interior partition for `clip_rect` and
/// `edges`. Guarantees zero overlap, zero gaps, and strip-sized capture bounds clamped to the
/// viewport.
pub fn compute_strip_layout(clip_rect: [f32; 4], edges: [ScrollFadeBlurEdge; 4]) -> StripLayout {
    let [cx0, cy0, cx1, cy1] = clip_rect;
    if !clip_rect.iter().all(|v| v.is_finite()) {
        return StripLayout::default();
    }
    let (vx0, vy0, vx1, vy1) = (cx0.floor(), cy0.floor(), cx1.ceil(), cy1.ceil());
    if !(vx1 > vx0 && vy1 > vy0) || !(vx1 - vx0).is_finite() || !(vy1 - vy0).is_finite() {
        return StripLayout::default();
    }
    let active = edges.map(ScrollFadeBlurEdge::is_active);
    if !active.iter().any(|&a| a) {
        return StripLayout::default();
    }
    let mid_y = (cy0 + (cy1 - cy0) * 0.5).round().clamp(vy0, vy1);
    let mid_x = (cx0 + (cx1 - cx0) * 0.5).round().clamp(vx0, vx1);

    let split_top = if active[1] {
        let inner = (cy0 + edges[1].strip_width_px).ceil();
        (if active[3] { inner.min(mid_y) } else { inner.min(vy1) }).max(vy0)
    } else {
        vy0
    };
    let split_bot = if active[3] {
        (cy1 - edges[3].strip_width_px).floor().max(split_top).min(vy1)
    } else {
        vy1
    };
    let has_mid_y = split_bot > split_top;
    let split_left = if active[0] && has_mid_y {
        let inner = (cx0 + edges[0].strip_width_px).ceil();
        (if active[2] { inner.min(mid_x) } else { inner.min(vx1) }).max(vx0)
    } else {
        vx0
    };
    let split_right = if active[2] && has_mid_y {
        (cx1 - edges[2].strip_width_px).floor().max(split_left).min(vx1)
    } else {
        vx1
    };

    let mut strips = [None; 4];

    if active[1] && split_top > vy0 {
        let reach = edges[1].strip_width_px.max((3.0 * edges[1].sigma_edge_px).ceil()) + 2.0;
        let cap_y1 = (cy0 + reach).ceil().min(vy1).max(split_top);
        let vis = [vx0, vy0, vx1, split_top];
        strips[1] = Some(StripGeometry {
            edge: 1,
            vis_rect: vis,
            tmp_rect: vis,
            cap_rect: [vx0, vy0, vx1, cap_y1],
            strip_width_px: edges[1].strip_width_px,
            sigma_edge_px: edges[1].sigma_edge_px,
            edge_dir: [cx0, cy0, 0.0, 1.0],
        });
    }
    if active[3] && vy1 > split_bot {
        let reach = edges[3].strip_width_px.max((3.0 * edges[3].sigma_edge_px).ceil()) + 2.0;
        let cap_y0 = (cy1 - reach).floor().max(vy0).min(split_bot);
        let vis = [vx0, split_bot, vx1, vy1];
        strips[3] = Some(StripGeometry {
            edge: 3,
            vis_rect: vis,
            tmp_rect: vis,
            cap_rect: [vx0, cap_y0, vx1, vy1],
            strip_width_px: edges[3].strip_width_px,
            sigma_edge_px: edges[3].sigma_edge_px,
            edge_dir: [cx1, cy1, 0.0, -1.0],
        });
    }
    if active[0] && split_left > vx0 && has_mid_y {
        let reach = edges[0].strip_width_px.max((3.0 * edges[0].sigma_edge_px).ceil()) + 2.0;
        let cap_x1 = (cx0 + reach).ceil().min(vx1).max(split_left);
        let y_pad = if split_top > vy0 || split_bot < vy1 { (3.0 * edges[0].sigma_edge_px).ceil() } else { 0.0 };
        let cap_y0 = (split_top - y_pad).max(vy0);
        let cap_y1 = (split_bot + y_pad).min(vy1);
        strips[0] = Some(StripGeometry {
            edge: 0,
            vis_rect: [vx0, split_top, split_left, split_bot],
            tmp_rect: [vx0, cap_y0, split_left, cap_y1],
            cap_rect: [vx0, cap_y0, cap_x1, cap_y1],
            strip_width_px: edges[0].strip_width_px,
            sigma_edge_px: edges[0].sigma_edge_px,
            edge_dir: [cx0, cy0, 1.0, 0.0],
        });
    }
    if active[2] && vx1 > split_right && has_mid_y {
        let reach = edges[2].strip_width_px.max((3.0 * edges[2].sigma_edge_px).ceil()) + 2.0;
        let cap_x0 = (cx1 - reach).floor().max(vx0).min(split_right);
        let y_pad = if split_top > vy0 || split_bot < vy1 { (3.0 * edges[2].sigma_edge_px).ceil() } else { 0.0 };
        let cap_y0 = (split_top - y_pad).max(vy0);
        let cap_y1 = (split_bot + y_pad).min(vy1);
        strips[2] = Some(StripGeometry {
            edge: 2,
            vis_rect: [split_right, split_top, vx1, split_bot],
            tmp_rect: [split_right, cap_y0, vx1, cap_y1],
            cap_rect: [cap_x0, cap_y0, vx1, cap_y1],
            strip_width_px: edges[2].strip_width_px,
            sigma_edge_px: edges[2].sigma_edge_px,
            edge_dir: [cx1, cy1, -1.0, 0.0],
        });
    }

    let interior = (split_right > split_left && split_bot > split_top)
        .then_some([split_left, split_top, split_right, split_bot]);

    StripLayout { strips, interior, viewport_bounds: [vx0, vy0, vx1, vy1] }
}

/// GPU uniform block shared by Pass 1 (`BLUR_PASS_WGSL`) and Pass 2 (`COMPOSITE_WGSL`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ScrollFadeBlurUniforms {
    /// `[edge_origin_x, edge_origin_y, inward_dir_x, inward_dir_y]`.
    pub edge_dir: [f32; 4],
    /// `[strip_width_px, sigma_edge_px, tex_origin_x, tex_origin_y]`.
    pub curve_origin: [f32; 4],
    /// `[valid_lo_x, valid_lo_y, valid_hi_x, valid_hi_y]` in sampled texture pixels.
    pub valid_bounds: [f32; 4],
    /// `[pass_origin_x, pass_origin_y, axis_x, axis_y]`.
    pub pass_axis: [f32; 4],
}

const _: () = {
    assert!(size_of::<ScrollFadeBlurUniforms>() == 64);
    assert!(offset_of!(ScrollFadeBlurUniforms, edge_dir) == 0);
    assert!(offset_of!(ScrollFadeBlurUniforms, curve_origin) == 16);
    assert!(offset_of!(ScrollFadeBlurUniforms, valid_bounds) == 32);
    assert!(offset_of!(ScrollFadeBlurUniforms, pass_axis) == 48);
};
crate::pod::impl_pod_zeroable!(ScrollFadeBlurUniforms {
    edge_dir: [f32; 4], curve_origin: [f32; 4], valid_bounds: [f32; 4], pass_axis: [f32; 4],
});

/// Returns `true` when `sync` still has an unsubmitted encoder write or reader.
#[inline]
pub(super) fn strip_sync_busy(sync: &super::encode::TargetEncodeSync) -> bool {
    sync.has_unsubmitted() || sync.has_unsubmitted_readers()
}

/// Drops an [`OwnedTexture`](rune_staging::OwnedTexture) without calling `.destroy()` on `wasm32`
/// when `skip_destroy` is `true`, letting WebGPU GC collect it after an untracked raw encoder ends.
#[inline]
pub(super) fn release_owned_texture(tex: rune_staging::OwnedTexture, skip_destroy: bool) {
    if skip_destroy {
        drop(tex.into_inner());
        return;
    }
    drop(tex);
}

/// Drops an [`OwnedBuffer`](rune_staging::OwnedBuffer) without calling `.destroy()` on `wasm32`
/// when `skip_destroy` is `true`, letting WebGPU GC collect it after an untracked raw encoder ends.
#[inline]
pub(super) fn release_owned_buffer(buf: rune_staging::OwnedBuffer, skip_destroy: bool) {
    if skip_destroy {
        drop(buf.into_inner());
        return;
    }
    drop(buf);
}

/// Returns `true` when `sync` records a confirmed submitted encode for `ctx` with no pending
/// unsubmitted upload flush, device loss, or intervening upload-loss / device-error generation.
#[inline]
pub(super) fn strip_sync_confirmed(
    sync: &super::encode::TargetEncodeSync,
    encoded_lost_gen: u64,
    encoded_error_gen: u64,
    ctx: super::descriptor::DescriptorCtx,
    unsubmitted_flush: bool,
) -> bool {
    sync.is_confirmed()
        && !unsubmitted_flush
        && !ctx.device_lost
        && encoded_lost_gen == ctx.lost_gen
        && encoded_error_gen == ctx.error_gen
}

#[inline]
fn clamp_scissor_edge(v: f32, origin: f32, max: u32, ceil: bool) -> u32 {
    let rel = f64::from(v) - f64::from(origin);
    if !rel.is_finite() || rel <= 0.0 {
        return 0;
    }
    let snapped = if ceil { rel.ceil() } else { rel.floor() };
    if snapped >= f64::from(max) {
        max
    } else {
        snapped as u32
    }
}

/// Clamps `[x, y, width, height]` to `[0, 0, size[0], size[1]]` with saturating integer math,
/// returning `None` when the target or clamped result is empty or out of bounds.
#[inline]
pub(crate) fn clamp_scissor_rect(rect: [u32; 4], size: [u32; 2]) -> Option<[u32; 4]> {
    let [x, y, w, h] = rect;
    if size[0] == 0 || size[1] == 0 || x >= size[0] || y >= size[1] || w == 0 || h == 0 {
        return None;
    }
    let x1 = x.saturating_add(w).min(size[0]);
    let y1 = y.saturating_add(h).min(size[1]);
    if x1 <= x || y1 <= y {
        return None;
    }
    Some([x, y, x1 - x, y1 - y])
}

/// Intersects two `[x, y, width, height]` scissor rects using saturating integer math, returning
/// `None` when the intersection is empty.
#[inline]
pub(crate) fn intersect_scissor_rects(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[0].saturating_add(a[2]).min(b[0].saturating_add(b[2]));
    let y1 = a[1].saturating_add(a[3]).min(b[1].saturating_add(b[3]));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0, y0, x1 - x0, y1 - y0])
}

/// Converts window-space `[x0, y0, x1, y1]` into a clamped, non-empty scissor `[x, y, w, h]`
/// inside attachment `size` rooted at `origin`, intersected with optional `outer` and `bound`
/// rects via saturating integer math. Rejects non-finite inputs and zero-area / OOB results.
pub(crate) fn scissor_for_rect_bounded(
    rect: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    if size[0] == 0
        || size[1] == 0
        || !rect.iter().all(|v| v.is_finite())
        || !origin.iter().all(|v| v.is_finite())
        || !(rect[2] > rect[0] && rect[3] > rect[1])
    {
        return None;
    }
    let mut x0 = clamp_scissor_edge(rect[0], origin[0], size[0], false);
    let mut y0 = clamp_scissor_edge(rect[1], origin[1], size[1], false);
    let mut x1 = clamp_scissor_edge(rect[2], origin[0], size[0], true);
    let mut y1 = clamp_scissor_edge(rect[3], origin[1], size[1], true);
    for [ox, oy, ow, oh] in [outer, bound].into_iter().flatten() {
        x0 = x0.max(ox);
        y0 = y0.max(oy);
        x1 = x1.min(ox.saturating_add(ow));
        y1 = y1.min(oy.saturating_add(oh));
    }
    x1 = x1.min(size[0]);
    y1 = y1.min(size[1]);
    if x0 >= size[0] || y0 >= size[1] || x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0, y0, x1 - x0, y1 - y0])
}

/// Converts window-space `[x0, y0, x1, y1]` into a clamped, non-empty scissor `[x, y, w, h]`
/// inside attachment `size` rooted at `origin`, intersected with optional `outer`.
#[inline]
pub fn scissor_for_rect(
    rect: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    scissor_for_rect_bounded(rect, origin, size, outer, None)
}

/// Validates that `rect` is finite with a positive `>= 1` extent fitting inside non-zero
/// `max_size`, returning integer `[width, height]` without negative or overflowing `as u32`.
#[inline]
pub(crate) fn validated_strip_extent(rect: [f32; 4], max_size: [u32; 2]) -> Option<[u32; 2]> {
    if max_size[0] == 0 || max_size[1] == 0 || !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let w = f64::from(rect[2]) - f64::from(rect[0]);
    let h = f64::from(rect[3]) - f64::from(rect[1]);
    if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 {
        return None;
    }
    let wu = w.ceil();
    let hu = h.ceil();
    if wu > f64::from(max_size[0]) || hu > f64::from(max_size[1]) {
        return None;
    }
    Some([wu as u32, hu as u32])
}

/// Rounds a validated strip rect up to the layer pool bucket size without `u32` overflow,
/// returning `(bucket, extent)` or `None` when empty, non-finite, or larger than `max_dim`.
#[inline]
pub(crate) fn strip_bucket(rect: [f32; 4], max_dim: u32) -> Option<([u32; 2], [u32; 2])> {
    let extent = validated_strip_extent(rect, [max_dim, max_dim])?;
    let bw = extent[0].div_ceil(super::plan::BUCKET).checked_mul(super::plan::BUCKET)?;
    let bh = extent[1].div_ceil(super::plan::BUCKET).checked_mul(super::plan::BUCKET)?;
    if bw == 0 || bh == 0 || bw > max_dim || bh > max_dim {
        return None;
    }
    Some(([bw, bh], extent))
}

/// Borrowed lookup view for [`ChildCompositeKey`] so steady-state cache hits clone zero handles.
#[derive(Clone, Copy)]
pub(super) struct ChildCompositeSpec<'a> {
    pub target_identity: u64,
    pub bindings: u64,
    pub slab_gen: u64,
    pub src_slab_slot: u32,
    pub proj_offset: Option<u64>,
    pub used_custom_globals: bool,
    pub texture: &'a rune_gpu::Texture,
    pub globals: &'a rune_gpu::Buffer,
    pub proj_buffer: Option<&'a rune_gpu::Buffer>,
    pub sampler: &'a rune_gpu::Sampler,
    pub mip_sampler: Option<&'a rune_gpu::Sampler>,
    pub layout: &'a rune_gpu::BindGroupLayout,
}

impl<'a> ChildCompositeSpec<'a> {
    #[inline]
    pub(super) fn for_target(
        tc: &'a super::Target,
        fade_stops: Option<[f32; 2]>,
        main_globals: &'a rune_gpu::Buffer,
        bindings: u64,
        slab_gen: u64,
        src_slab_slot: u32,
        src_proj: Option<(&'a rune_gpu::Buffer, u64)>,
        sampler: &'a rune_gpu::Sampler,
        mip_sampler: Option<&'a rune_gpu::Sampler>,
        layout: &'a rune_gpu::BindGroupLayout,
    ) -> Self {
        let used_custom_globals = fade_stops.is_some() && tc.composite_globals.is_some();
        let globals = if used_custom_globals {
            tc.composite_globals.as_ref().map_or(main_globals, |(b, _)| &**b)
        } else {
            main_globals
        };
        Self {
            target_identity: tc.identity,
            bindings,
            slab_gen,
            src_slab_slot,
            proj_offset: src_proj.map(|(_, o)| o),
            used_custom_globals,
            texture: &*tc.texture,
            globals,
            proj_buffer: src_proj.map(|(b, _)| b),
            sampler,
            mip_sampler: mip_sampler.filter(|_| tc.texture.mip_level_count() > 1),
            layout,
        }
    }
}

pub use encode::{ChildComposite, ChildCompositeKey};

/// Number of packed pass-uniform slots per strip (`0` = Pass 1, `1` = Pass 2).
pub(super) const STRIP_UNIFORM_SLOTS: usize = 2;

/// Contiguous byte span covering Pass 1 (`0..64`) and Pass 2 (`256..320`) at the default
/// `256`-byte uniform-offset alignment.
pub(super) const PACKED_STRIP_UNIFORM_BYTES: usize =
    crate::layer_blur::MIN_UNIFORM_ALIGN as usize + super::descriptor::SCROLL_FADE_BLUR_UNIFORM_BYTES;

/// Initial slot capacity of the shared scroll-fade-blur composite quad vertex slab
/// (`16 * 128 B = 2 KiB`, fitting inside one `64 KiB` placed-buffer allocation).
pub(super) const INITIAL_QUAD_SLAB_CAP: usize = 16;

/// Upper bound on shared quad-slab slots (`128 MiB` at `128 B/slot`), preventing `usize` or `u64`
/// byte-size overflow on 32-bit targets as well as 64-bit targets.
const MAX_QUAD_SLAB_CAP: usize = 1 << 20;

/// Byte stride between Pass 1 and Pass 2 uniform slots inside one strip's packed uniform buffer.
#[inline]
pub(super) const fn strip_uniform_stride(min_uniform_align: u32) -> u64 {
    crate::layer_blur::packed_uniform_stride(
        size_of::<ScrollFadeBlurUniforms>() as u64,
        min_uniform_align,
    )
}

/// Packs Pass 1 and Pass 2 uniform blocks into one contiguous buffer for a single staging write
/// at the default `256`-byte stride, leaving the unread padding gap zeroed.
#[inline]
pub(super) fn pack_strip_uniforms(
    pass1: &ScrollFadeBlurUniforms,
    pass2: &ScrollFadeBlurUniforms,
) -> [u8; PACKED_STRIP_UNIFORM_BYTES] {
    const ALIGN: usize = crate::layer_blur::MIN_UNIFORM_ALIGN as usize;
    const U: usize = super::descriptor::SCROLL_FADE_BLUR_UNIFORM_BYTES;
    let mut packed = [0u8; PACKED_STRIP_UNIFORM_BYTES];
    packed[..U].copy_from_slice(bytemuck::bytes_of(pass1));
    packed[ALIGN..ALIGN + U].copy_from_slice(bytemuck::bytes_of(pass2));
    packed
}

/// Byte offset of `slot` inside the shared composite quad vertex slab.
#[inline]
pub(super) const fn quad_slot_offset(slot: usize) -> u64 {
    (slot as u64) * (super::descriptor::QUAD_BYTES as u64)
}

/// Power-of-two slot allocator for `ScrollFadeBlurState`'s shared composite quad vertex slab.
///
/// Released slots whose strip still has an unsubmitted encoder write or reader stay parked until
/// that encoder submits or drops, or until slab reallocation replaces the backing buffer.
#[derive(Default)]
pub(super) struct QuadSlotPool {
    next: usize,
    cap: usize,
    pub(super) free: Vec<usize>,
    pub(super) pending: Vec<(usize, Arc<super::encode::TargetEncodeSync>)>,
}

impl QuadSlotPool {
    #[inline]
    pub(super) const fn capacity(&self) -> usize {
        self.cap
    }

    pub(super) fn alloc(&mut self) -> Option<usize> {
        if let Some(slot) = self.free.pop() {
            return Some(slot);
        }
        if self.next >= MAX_QUAD_SLAB_CAP {
            return None;
        }
        let slot = self.next;
        self.next += 1;
        if self.next > self.cap {
            self.cap = self.next.max(INITIAL_QUAD_SLAB_CAP).next_power_of_two().min(MAX_QUAD_SLAB_CAP);
        }
        Some(slot)
    }

    pub(super) fn release(
        &mut self,
        slot: usize,
        sync: &Arc<super::encode::TargetEncodeSync>,
        buffer_replaced: bool,
    ) {
        if buffer_replaced || !strip_sync_busy(sync) {
            self.free.push(slot);
            return;
        }
        self.pending.push((slot, Arc::clone(sync)));
    }

    pub(super) fn reclaim(&mut self) {
        let free = &mut self.free;
        self.pending.retain(|(slot, sync)| {
            if !strip_sync_busy(sync) {
                free.push(*slot);
                return false;
            }
            true
        });
    }

    pub(super) fn on_buffer_replaced(&mut self) {
        for (slot, _) in self.pending.drain(..) {
            self.free.push(slot);
        }
    }

    pub(super) fn reset(&mut self) {
        self.next = 0;
        self.cap = 0;
        self.free = Vec::new();
        self.pending = Vec::new();
    }

}

/// Content fingerprint of one active blurred strip's captured source + Pass 1 blur output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StripRenderSig {
    pub cap_rect: [u32; 4],
    pub tmp_rect: [u32; 4],
    pub edge_dir: [u32; 4],
    pub valid_bounds: [u32; 4],
    pub curve: [u32; 2],
    pub format: rune_gpu::TextureFormat,
    pub srgb_blend: bool,
    pub fade_stops: [u32; 2],
    pub bindings: u64,
    pub atlas_gen: u64,
    pub image_gen: u64,
    pub exempt_hash: u64,
    pub len: u32,
    pub hash: (u64, u64),
}

/// Builds the 128-byte composite quad instance for one active blurred strip.
#[inline]
pub(super) fn strip_composite_quad(vis_rect: [f32; 4], layer: &super::plan::Layer) -> crate::Instance {
    let mut quad = crate::Instance::begin_layer(
        [vis_rect[0], vis_rect[1], vis_rect[2] - vis_rect[0], vis_rect[3] - vis_rect[1]],
        layer.clip,
        crate::LayerSpec { opacity: layer.opacity, blend: layer.blend, ..Default::default() },
    );
    quad.fade = layer.fade;
    quad
}

/// Stages `value` at byte `offset` in `buffer` via `staging` unless `slot` confirms identical
/// bytes are already resident, preserving `DescriptorCommit` write/skip accounting.
#[inline]
pub(super) fn write_pod_at<const N: usize, T: bytemuck::Pod>(
    commit: &mut super::descriptor::DescriptorCommit,
    slot: &mut super::descriptor::DescriptorSlot<N>,
    staging: &rune_staging::Staging,
    buffer: &rune_gpu::Buffer,
    offset: u64,
    value: &T,
    ctx: super::descriptor::DescriptorCtx,
) {
    let next = bytemuck::bytes_of(value);
    let wrote = if slot.needs_upload(next, ctx, commit) {
        staging.write_buffer(buffer, offset, next);
        true
    } else {
        false
    };
    commit.note(wrote);
}

#[inline]
pub(super) fn rect_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > b[0] && a[0] < b[2] && a[3] > b[1] && a[1] < b[3]
}

#[inline]
pub(super) fn strip_bucket_fits(
    tex: &rune_gpu::Texture,
    want: [u32; 2],
    format: rune_gpu::TextureFormat,
) -> bool {
    let (w, h) = (tex.width(), tex.height());
    w > 0 && h > 0 && want[0] > 0 && want[1] > 0
        && tex.format() == format
        && w >= want[0]
        && h >= want[1]
        && u64::from(w) * u64::from(h)
            <= u64::from(want[0]).saturating_mul(u64::from(want[1])).saturating_mul(2)
}

pub(super) fn compute_strip_render_sig(
    renderer: &crate::Renderer,
    layer_index: usize,
    geom: &StripGeometry,
    valid_bounds: [f32; 4],
    exempt: &[ScrollFadeExemptRange],
    instances: &[crate::Instance],
) -> Option<StripRenderSig> {
    use super::LayersFxSlotExt as _;
    use super::plan::Disposition;

    let fx = renderer.layers.fx.layers_ref()?;
    let l = fx.plan[layer_index];
    let start = (l.begin as usize).checked_add(1)?;
    let end = l.end as usize;
    if start > end || end > instances.len() {
        return None;
    }
    let ef = renderer.effects.partition_point(|(at, _)| *at <= l.begin);
    if renderer.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
        return None;
    }
    #[cfg(feature = "media")]
    if let Some(s) = &renderer.surfaces
        && (0..s.len()).any(|k| {
            let before = s.before_instance(k);
            before > l.begin && before <= l.end
        })
    {
        return None;
    }
    let (mut child_h1, mut child_h2) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
    for (child_idx, child) in fx.plan.iter().enumerate().skip(layer_index + 1) {
        if child.begin >= l.end {
            break;
        }
        if child.cache.is_some()
            || child.shader.is_some()
            || child.mask.is_some()
            || child.motion_blur.is_some()
            || child.drop_shadow.is_some()
            || child.scroll_fade_blur.is_some()
            || child.fade_stops.is_some()
        {
            return None;
        }
        let disp = fx.planner.dispositions.get(child_idx).copied()?;
        let (tag, dr) = match disp {
            Disposition::Skip => (0u32, [0.0; 4]),
            Disposition::Inline => (1u32, [0.0; 4]),
            Disposition::InlineCutout(_) => (5u32, [0.0; 4]),
            Disposition::Render { rect, cache: None } => (2u32, rect),
            _ => return None,
        };
        let r = crate::hash_bits::f32x4_bits(dr);
        crate::hash_bits::mix_words(
            &mut child_h1,
            &mut child_h2,
            &[tag, r[0], r[1], r[2], r[3], crate::hash_bits::f32_bits(child.blur)],
        );
    }
    let slice = &instances[start..end];
    let has_images = slice.iter().any(|i| i.kind() == Some(crate::Kind::Image));
    let (mut h1, mut h2) = crate::hash_bits::hash_instances(slice);
    crate::hash_bits::mix_words(
        &mut h1,
        &mut h2,
        &[child_h1 as u32, (child_h1 >> 32) as u32, child_h2 as u32, (child_h2 >> 32) as u32],
    );
    Some(StripRenderSig {
        cap_rect: crate::hash_bits::f32x4_bits(geom.cap_rect),
        tmp_rect: crate::hash_bits::f32x4_bits(geom.tmp_rect),
        edge_dir: crate::hash_bits::f32x4_bits(geom.edge_dir),
        valid_bounds: crate::hash_bits::f32x4_bits(valid_bounds),
        curve: [
            crate::hash_bits::f32_bits(geom.strip_width_px),
            crate::hash_bits::f32_bits(geom.sigma_edge_px),
        ],
        format: renderer.layer_format(),
        srgb_blend: renderer.srgb_blend,
        fade_stops: [
            crate::hash_bits::f32_bits(renderer.fade_stops[0]),
            crate::hash_bits::f32_bits(renderer.fade_stops[1]),
        ],
        bindings: renderer.layers.bindings,
        atlas_gen: renderer.layers.atlas_content_gen,
        image_gen: if has_images { renderer.layers.image_content_gen } else { 0 },
        exempt_hash: hash_exempt(exempt),
        len: slice.len() as u32,
        hash: (h1, h2),
    })
}

pub(super) fn hash_exempt(exempt: &[ScrollFadeExemptRange]) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_usize(exempt.len());
    for ex in exempt {
        h.write_u32(ex.start);
        h.write_u32(ex.end);
        h.write_u8(ex.edge_mask);
    }
    h.finish()
}

#[cfg(test)]
mod tests;
