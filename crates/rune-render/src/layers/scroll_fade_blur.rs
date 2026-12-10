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
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use super::*;

pub mod encode;
pub mod gpu;

pub use gpu::ScrollFadeBlurState;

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

    /// Shifts `layer_instance` and every exempt range by signed/unsigned insertion delta.
    pub fn shift_instances_from(&mut self, at: u32, delta: u32) {
        if self.layer_instance >= at {
            self.layer_instance = self.layer_instance.saturating_add(delta);
        }
        for r in &mut self.exempt_ranges {
            if r.start >= at {
                r.start = r.start.saturating_add(delta);
            }
            if r.end >= at {
                r.end = r.end.saturating_add(delta);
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
    let (vx0, vy0, vx1, vy1) = (cx0.floor(), cy0.floor(), cx1.ceil(), cy1.ceil());
    if !(vx1 > vx0 && vy1 > vy0) {
        return StripLayout::default();
    }
    let active = edges.map(ScrollFadeBlurEdge::is_active);
    if !active.iter().any(|&a| a) {
        return StripLayout::default();
    }
    let mid_y = ((cy0 + cy1) * 0.5).round().clamp(vy0, vy1);
    let mid_x = ((cx0 + cx1) * 0.5).round().clamp(vx0, vx1);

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
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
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

/// Shared progressive 1D paired-bilinear Gaussian WGSL helper (expects module-scope
/// `sample_clamped(p: vec2<f32>, vb: vec4<f32>) -> vec4<f32>`).
const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#"
fn progressive_gaussian_1d(p: vec2<f32>, axis: vec2<f32>, sigma: f32, vb: vec4<f32>) -> vec4<f32> {
    if (sigma <= 0.05) {
        return sample_clamped(p, vb);
    }
    let radius = ceil(3.0 * sigma);
    let step = max(1.0, radius / 96.0);
    let inv_2s2 = 0.5 / (sigma * sigma);
    var acc = sample_clamped(p, vb);
    var wsum = 1.0;
    for (var k = 0u; k < 48u; k = k + 1u) {
        let o0 = (f32(k) * 2.0 + 1.0) * step;
        if (o0 > radius) {
            break;
        }
        let w0 = exp(-(o0 * o0) * inv_2s2);
        let o1 = o0 + step;
        var w1 = 0.0;
        if (o1 <= radius) {
            w1 = exp(-(o1 * o1) * inv_2s2);
        }
        let w = w0 + w1;
        let off = o0 + step * (w1 / max(w, 1e-8));
        let d = axis * off;
        acc = acc + (sample_clamped(p + d, vb) + sample_clamped(p - d, vb)) * w;
        wsum = wsum + 2.0 * w;
    }
    return acc / wsum;
}
"#;

/// Pass 1 fullscreen-triangle WGSL shader: 1D progressive Gaussian along the fade axis (`src` -> `tmp`).
const BLUR_PASS_BODY_WGSL: &str = r#"
struct ScrollFadeBlurUniforms {
    edge_dir: vec4<f32>,
    curve_origin: vec4<f32>,
    valid_bounds: vec4<f32>,
    pass_axis: vec4<f32>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var<uniform> u: ScrollFadeBlurUniforms;

@vertex
fn vs(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32((v << 1u) & 2u) * 2.0 - 1.0, f32(v & 2u) * 2.0 - 1.0, 0.0, 1.0);
}

fn sample_clamped(p: vec2<f32>, vb: vec4<f32>) -> vec4<f32> {
    let clamped = clamp(p, vb.xy, vb.zw);
    let dims = vec2<f32>(textureDimensions(source));
    return textureSampleLevel(source, linear_sampler, clamped / dims, 0.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let screen = p.xy + u.pass_axis.xy;
    let dist_inward = dot(screen - u.edge_dir.xy, u.edge_dir.zw);
    let d = clamp(1.0 - dist_inward / max(u.curve_origin.x, 1e-4), 0.0, 1.0);
    let sigma = u.curve_origin.y * d * d;
    let src_p = screen - u.curve_origin.zw;
    return progressive_gaussian_1d(src_p, u.pass_axis.zw, sigma, u.valid_bounds);
}
"#;

/// Pass 2 composite quad WGSL shader body (appended to `clip.wgsl`): 1D progressive Gaussian along
/// the cross axis fused with `clip_alpha_stops` (applied AFTER blur).
const COMPOSITE_BODY_WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct ScrollFadeBlurUniforms {
    edge_dir: vec4<f32>,
    curve_origin: vec4<f32>,
    valid_bounds: vec4<f32>,
    pass_axis: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;
@group(1) @binding(0) var<uniform> u: ScrollFadeBlurUniforms;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) fill: vec4<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let screen = i.rect.xy + corner * i.rect.zw;
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.fill = i.fill;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn sample_clamped(p: vec2<f32>, vb: vec4<f32>) -> vec4<f32> {
    let clamped = clamp(p, vb.xy, vb.zw);
    let dims = vec2<f32>(textureDimensions(images));
    return textureSampleLevel(images, image_sampler, clamped / dims, 0.0);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let mask_a = i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw);
    if (mask_a <= 0.0) {
        discard;
    }
    let dist_inward = dot(screen - u.edge_dir.xy, u.edge_dir.zw);
    let d = clamp(1.0 - dist_inward / max(u.curve_origin.x, 1e-4), 0.0, 1.0);
    let sigma = u.curve_origin.y * d * d;
    let p_tmp = screen - u.curve_origin.zw;
    let blurred = progressive_gaussian_1d(p_tmp, u.pass_axis.zw, sigma, u.valid_bounds);
    return blurred * mask_a;
}
"#;

/// Complete WGSL source for Pass 1 (1D fade-axis blur).
pub fn pass1_source() -> String {
    [BLUR_PASS_BODY_WGSL, "\n", PROGRESSIVE_GAUSSIAN_WGSL].concat()
}

/// Complete WGSL source for Pass 2 (`clip.wgsl` + cross-axis blur + fade composite).
pub fn composite_source() -> String {
    [super::super::uber_wgsl::CLIP, "\n", COMPOSITE_BODY_WGSL, "\n", PROGRESSIVE_GAUSSIAN_WGSL].concat()
}

/// Lazily compiled pipelines for Pass 1 (fade-axis blur into `layer_format`) and Pass 2
/// (cross-axis blur + alpha fade composite into `(format, blend_mode)`).
pub struct ScrollFadeBlurPipelines {
    pub pass1_bind_layout: wgpu::BindGroupLayout,
    pass1_layout: wgpu::PipelineLayout,
    pass1_shader: Option<wgpu::ShaderModule>,
    pass1_entries: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    pub pass2_uniform_layout: wgpu::BindGroupLayout,
    pass2_layout: wgpu::PipelineLayout,
    pass2_shader: Option<wgpu::ShaderModule>,
    pass2_entries: Vec<(wgpu::TextureFormat, BlendMode, wgpu::RenderPipeline)>,
}

impl ScrollFadeBlurPipelines {
    pub fn new(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout) -> Self {
        let pass1_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scroll fade blur pass1"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(size_of::<ScrollFadeBlurUniforms>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let pass1_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scroll fade blur pass1"),
            bind_group_layouts: &[Some(&pass1_bind_layout)],
            immediate_size: 0,
        });

        let pass2_uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scroll fade blur pass2"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(size_of::<ScrollFadeBlurUniforms>() as u64),
                },
                count: None,
            }],
        });
        let pass2_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scroll fade blur composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&pass2_uniform_layout)],
            immediate_size: 0,
        });

        Self {
            pass1_bind_layout,
            pass1_layout,
            pass1_shader: None,
            pass1_entries: Vec::new(),
            pass2_uniform_layout,
            pass2_layout,
            pass2_shader: None,
            pass2_entries: Vec::new(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn drop_shader_modules(&mut self) {
        self.pass1_shader = None;
        self.pass2_shader = None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_modules(&self) -> (bool, bool) {
        (self.pass1_shader.is_some(), self.pass2_shader.is_some())
    }

    pub fn ensure_pass1(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pass1_entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        let pass1_shader: &wgpu::ShaderModule = self.pass1_shader.get_or_insert_with(|| {
            let pass1_wgsl = pass1_source();
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scroll fade blur pass1"),
                source: wgpu::ShaderSource::Wgsl(pass1_wgsl.into()),
            })
        });
        let pipeline_cache = super::super::pipelines::cache::wgpu_pipeline_cache(device);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scroll fade blur pass1"),
            layout: Some(&self.pass1_layout),
            vertex: wgpu::VertexState {
                module: pass1_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: pass1_shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: pipeline_cache.as_ref(),
        });
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.pass1_entries.push((format, pipeline));
    }

    pub fn ensure_pass2(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, blend: BlendMode) {
        if self.pass2_entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        let pass2_shader: &wgpu::ShaderModule = self.pass2_shader.get_or_insert_with(|| {
            let pass2_wgsl = composite_source();
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scroll fade blur composite"),
                source: wgpu::ShaderSource::Wgsl(pass2_wgsl.into()),
            })
        });
        let pipeline_cache = super::super::pipelines::cache::wgpu_pipeline_cache(device);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scroll fade blur composite"),
            layout: Some(&self.pass2_layout),
            vertex: wgpu::VertexState {
                module: pass2_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(super::super::metallib::uber_vertex_layout())],
            },
            primitive: super::super::metallib::uber_primitive(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: pass2_shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(super::super::blend_mode_state(blend)),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: pipeline_cache.as_ref(),
        });
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.pass2_entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        // At most `BlendMode::COUNT` distinct modes: dedup on the stack in first-seen order.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.pass2_entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure_pass2(device, format, mode);
        }
    }

    #[inline]
    pub fn get_pass1(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
        self.pass1_entries.iter().find(|(f, _)| *f == format).map(|(_, p)| p)
    }

    #[inline]
    pub fn get_pass2(&self, format: wgpu::TextureFormat, blend: BlendMode) -> Option<&wgpu::RenderPipeline> {
        self.pass2_entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }
}
