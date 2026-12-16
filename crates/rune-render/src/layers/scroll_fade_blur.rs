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

use super::*;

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

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying progressive
/// scroll-fade blur (distinct from `0.0` plain, `1.0` `El::cache`, `2.0` `El::shader`,
/// `3.0` affine, `4.0` linear alpha mask, `5.0` perspective, and `6.0` motion blur).
pub const LAYER_SCROLL_FADE_BLUR_PARAM: f32 = 7.0;

/// Minimum active edge blur standard deviation in device pixels below which strip blur is skipped.
pub const MIN_SCROLL_FADE_BLUR_PX: f32 = 1e-3;

/// Per-edge progressive blur parameters for one side (`0` left, `1` top, `2` right, `3` bottom)
/// of a [`LayerScrollFadeBlurDraw`], in window device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollFadeBlurEdge {
    /// Active strip width in device pixels (`0.0` when this edge is not blurred).
    pub strip_width_px: f32,
    /// Effective Gaussian standard deviation at the viewport edge (`sigma_pt * scale * strength`),
    /// clamped to `0.0..=MAX_SIGMA`. `0.0` when inactive.
    pub sigma_edge_px: f32,
}

impl ScrollFadeBlurEdge {
    #[inline]
    pub fn is_active(self) -> bool {
        self.strip_width_px.is_finite()
            && self.sigma_edge_px.is_finite()
            && self.strip_width_px > 0.0
            && self.sigma_edge_px > MIN_SCROLL_FADE_BLUR_PX
    }
}

/// Exempt sticky-subtree instance range inside a [`LayerScrollFadeBlurDraw`] scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollFadeExemptRange {
    /// Inclusive start instance index inside `layer_instance + 1 .. end`.
    pub start: u32,
    /// Exclusive end instance index inside `layer_instance + 1 .. end`.
    pub end: u32,
    /// Bitmask of edges (`1 << edge`, `0..4`) this sticky subtree is exempt from.
    pub edge_mask: u8,
}

/// Per-viewport progressive scroll-fade blur record emitted beside `Runtime::instances`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerScrollFadeBlurDraw {
    /// Index of the opening `Kind::Layer` marker in the frame's `Instance` stream.
    pub layer_instance: u32,
    /// Viewport clip rect `[x0, y0, x1, y1]` in window/local device pixels.
    pub clip_rect: [f32; 4],
    /// Per-edge blur parameters `[left, top, right, bottom]`.
    pub edges: [ScrollFadeBlurEdge; 4],
    /// Nested sticky subtrees inside `layer_instance..end` that stay sharp and paint after strips.
    pub exempt_ranges: Vec<ScrollFadeExemptRange>,
    /// Canonical bitwise hash packed into the opening `Kind::Layer` marker's `uv`.
    pub state_hash: u64,
}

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

fn hash_state(
    clip_rect: [f32; 4],
    edges: [ScrollFadeBlurEdge; 4],
    exempt_ranges: &[ScrollFadeExemptRange],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in clip_rect {
        h.write_u32(canon_bits(v));
    }
    for e in edges {
        h.write_u32(canon_bits(e.strip_width_px));
        h.write_u32(canon_bits(e.sigma_edge_px));
    }
    h.write_usize(exempt_ranges.len());
    for r in exempt_ranges {
        h.write_u32(r.start);
        h.write_u32(r.end);
        h.write_u8(r.edge_mask);
    }
    h.finish()
}

impl LayerScrollFadeBlurDraw {
    /// Builds a sanitized `LayerScrollFadeBlurDraw`, or returns `None` when no edge has active
    /// progressive blur or `clip_rect` is empty.
    pub fn new(
        layer_instance: u32,
        clip_rect: [f32; 4],
        raw_edges: [ScrollFadeBlurEdge; 4],
    ) -> Option<Self> {
        let clip_rect = clip_rect.map(clean_f32);
        if !(clip_rect[2] > clip_rect[0] && clip_rect[3] > clip_rect[1]) {
            return None;
        }
        let mut edges = [ScrollFadeBlurEdge::default(); 4];
        let mut any = false;
        for (dst, src) in edges.iter_mut().zip(raw_edges) {
            let w = clean_f32(src.strip_width_px).max(0.0);
            let s = clean_f32(src.sigma_edge_px).clamp(0.0, layer_blur::MAX_SIGMA);
            if w > 0.0 && s > MIN_SCROLL_FADE_BLUR_PX {
                *dst = ScrollFadeBlurEdge { strip_width_px: w, sigma_edge_px: s };
                any = true;
            }
        }
        if !any {
            return None;
        }
        let state_hash = hash_state(clip_rect, edges, &[]);
        Some(Self { layer_instance, clip_rect, edges, exempt_ranges: Vec::new(), state_hash })
    }

    /// Recomputes `state_hash` after `exempt_ranges` are finalized on layer close.
    pub fn refresh_hash(&mut self) {
        self.state_hash = hash_state(self.clip_rect, self.edges, &self.exempt_ranges);
    }

    /// Translates `clip_rect` in device pixels (used by isolated subtree and scaled captures).
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let dx = clean_f32(dx);
        let dy = clean_f32(dy);
        self.clip_rect[0] += dx;
        self.clip_rect[1] += dy;
        self.clip_rect[2] += dx;
        self.clip_rect[3] += dy;
        self.refresh_hash();
    }

    /// Shifts `layer_instance` and every half-open `[start, end)` exempt range by `delta` for
    /// insertions at `at`, preserving exclusive-end semantics so insertions at `== r.end` do not
    /// absorb a following sibling.
    pub fn shift_instances_from(&mut self, at: u32, delta: u32) {
        if self.layer_instance >= at {
            self.layer_instance = self.layer_instance.saturating_add(delta);
        }
        for r in &mut self.exempt_ranges {
            if r.start < r.end {
                if r.start >= at {
                    r.start = r.start.saturating_add(delta);
                }
                if r.end > at {
                    r.end = r.end.saturating_add(delta);
                }
            } else if r.start >= at {
                r.start = r.start.saturating_add(delta);
                r.end = r.start;
            }
        }
        self.refresh_hash();
    }

    /// Evaluates the quadratic edge blur standard deviation `sigma(d) = sigma_edge * d²` at
    /// window device-pixel coordinate `pos` for `edge` (`0` left, `1` top, `2` right, `3` bottom).
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn eval_sigma(&self, edge: usize, pos: [f32; 2]) -> f32 {
        let e = self.edges[edge];
        if !e.is_active() {
            return 0.0;
        }
        let dist_inward = match edge {
            0 => pos[0] - self.clip_rect[0],
            1 => pos[1] - self.clip_rect[1],
            2 => self.clip_rect[2] - pos[0],
            _ => self.clip_rect[3] - pos[1],
        };
        let d = (1.0 - dist_inward / e.strip_width_px).clamp(0.0, 1.0);
        e.sigma_edge_px * d * d
    }

    /// Computes the disjoint integer-aligned strip + interior partition for this viewport.
    pub fn strip_layout(&self) -> StripLayout {
        compute_strip_layout(self.clip_rect, self.edges)
    }
}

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
            layout,
        }
    }
}

/// Exact GPU resource-identity key for a cached strip child-composite `BindGroup`.
///
/// Stores ref-counted GPU handles alongside monotonic layer, binding, and slab generations so
/// recycled allocator slots or raw pointers cannot alias a replacement texture, uniform buffer,
/// projection slab, sampler, or bind-group layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildCompositeKey {
    pub target_identity: u64,
    pub bindings: u64,
    pub slab_gen: u64,
    pub src_slab_slot: u32,
    pub proj_offset: Option<u64>,
    pub used_custom_globals: bool,
    pub texture: rune_gpu::Texture,
    pub globals: rune_gpu::Buffer,
    pub proj_buffer: Option<rune_gpu::Buffer>,
    pub sampler: rune_gpu::Sampler,
    pub layout: rune_gpu::BindGroupLayout,
}

impl ChildCompositeKey {
    #[inline]
    pub(super) fn from_spec(spec: &ChildCompositeSpec<'_>) -> Self {
        Self {
            target_identity: spec.target_identity,
            bindings: spec.bindings,
            slab_gen: spec.slab_gen,
            src_slab_slot: spec.src_slab_slot,
            proj_offset: spec.proj_offset,
            used_custom_globals: spec.used_custom_globals,
            texture: spec.texture.clone(),
            globals: spec.globals.clone(),
            proj_buffer: spec.proj_buffer.cloned(),
            sampler: spec.sampler.clone(),
            layout: spec.layout.clone(),
        }
    }

    #[inline]
    pub(super) fn matches(&self, spec: &ChildCompositeSpec<'_>) -> bool {
        self.target_identity == spec.target_identity
            && self.bindings == spec.bindings
            && self.slab_gen == spec.slab_gen
            && self.src_slab_slot == spec.src_slab_slot
            && self.proj_offset == spec.proj_offset
            && self.used_custom_globals == spec.used_custom_globals
            && self.texture == *spec.texture
            && self.globals == *spec.globals
            && self.proj_buffer.as_ref() == spec.proj_buffer
            && self.sampler == *spec.sampler
            && self.layout == *spec.layout
    }
}

/// Cached projection-rebound composite `BindGroup` for one direct isolated child layer
/// overlapping a blurred strip's capture rect.
pub struct ChildComposite {
    pub child_idx: usize,
    pub key: ChildCompositeKey,
    pub bind_group: rune_gpu::BindGroup,
    pub(super) used: bool,
}

#[inline]
pub(super) fn trim_child_composites(entries: &mut Vec<ChildComposite>) {
    if entries.capacity() > 16 && entries.len().saturating_mul(4) <= entries.capacity() {
        entries.shrink_to(entries.len().max(8));
    }
}

#[cfg(test)]
mod tests;
