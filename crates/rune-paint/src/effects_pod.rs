//! GPU-free layer-effect draw descriptors and blur-cohort reservation PODs shared between
//! `rune-paint`, `rune-render`, and the CPU software rasterizer.

#![forbid(unsafe_code)]

use std::hash::Hasher;

pub use crate::{MAX_LAYER_BLUR_SIGMA, layer_blur_sigma};
use crate::{MAX_MASK_STOPS, MAX_MOTION_BLUR_RADIUS};

#[inline]
fn clean_f32(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

#[inline]
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}

/// One viewport-visible entering/exiting presence-blur reservation collected during paint
/// (including delayed nodes still waiting at `opacity == 0`) so Frame 1 packs the full cohort
/// into a single atlas allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlurCohortSlot {
    pub node_id: u64,
    pub rect: [i32; 4],
    pub needs_direct_scratch: bool,
}

/// Sentinel in `Instance::params[3]` on a `Kind::Layer` marker carrying a linear alpha mask.
pub const LAYER_MASK_PARAM: f32 = 4.0;

/// Per-layer linear-gradient alpha mask record emitted beside `Runtime::instances`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerMaskDraw {
    pub layer_instance: u32,
    pub box_rect: [f32; 4],
    pub angle: f32,
    pub stop_count: u8,
    pub stops: [[f32; 2]; MAX_MASK_STOPS],
    pub state_hash: u64,
}

fn hash_mask_state(
    box_rect: [f32; 4],
    angle: f32,
    stop_count: u8,
    stops: &[[f32; 2]; MAX_MASK_STOPS],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in box_rect {
        h.write_u32(canon_bits(v));
    }
    h.write_u32(canon_bits(angle));
    h.write_u8(stop_count);
    for &[t, a] in &stops[..usize::from(stop_count).min(MAX_MASK_STOPS)] {
        h.write_u32(canon_bits(t));
        h.write_u32(canon_bits(a));
    }
    h.finish()
}

impl LayerMaskDraw {
    /// Builds a normalized `LayerMaskDraw` from sorted `(position, alpha)` stops.
    pub fn new(
        layer_instance: u32,
        box_rect: [f32; 4],
        angle: f32,
        raw_stops: &[(f32, f32)],
    ) -> Self {
        let angle = clean_f32(angle);
        let box_rect = box_rect.map(|v| if v.is_finite() { v } else { 0.0 });
        let count = raw_stops.len().min(MAX_MASK_STOPS);
        let mut stops = [[0.0f32; 2]; MAX_MASK_STOPS];
        for (dst, &(t, a)) in stops.iter_mut().zip(raw_stops.iter().take(count)) {
            let tc = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
            let ac = if a.is_nan() { 0.0 } else { a.clamp(0.0, 1.0) };
            *dst = [
                if tc == 0.0 { 0.0 } else { tc },
                if ac == 0.0 { 0.0 } else { ac },
            ];
        }
        let stop_count = count as u8;
        let state_hash = hash_mask_state(box_rect, angle, stop_count, &stops);
        Self {
            layer_instance,
            box_rect,
            angle,
            stop_count,
            stops,
            state_hash,
        }
    }

    /// Translates the element gradient box in device pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.box_rect[0] += dx;
        self.box_rect[1] += dy;
        self.state_hash = hash_mask_state(self.box_rect, self.angle, self.stop_count, &self.stops);
    }

    /// Returns `(center, axis)` matching the CSS gradient line formula
    /// `t = 0.5 + dot(pos - center, axis)`.
    #[inline]
    pub fn center_and_axis(&self) -> ([f32; 2], [f32; 2]) {
        let [x, y, w, h] = self.box_rect;
        let (sin, cos) = self.angle.sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = (dx.abs() * w.max(0.0) + dy.abs() * h.max(0.0)).max(1e-3);
        ([x + w * 0.5, y + h * 0.5], [dx / span, dy / span])
    }

    /// Evaluates the mask alpha at device-pixel coordinate `pos`, matching WGSL `eval_mask_alpha`.
    pub fn eval_alpha(&self, pos: [f32; 2]) -> f32 {
        let count = usize::from(self.stop_count).min(MAX_MASK_STOPS);
        if count == 0 {
            return 1.0;
        }
        let first = self.stops[0];
        if count == 1 {
            return first[1].clamp(0.0, 1.0);
        }
        let (center, axis) = self.center_and_axis();
        let t = 0.5 + (pos[0] - center[0]) * axis[0] + (pos[1] - center[1]) * axis[1];
        if t < first[0] {
            return first[1].clamp(0.0, 1.0);
        }
        let last = self.stops[count - 1];
        if t >= last[0] {
            return last[1].clamp(0.0, 1.0);
        }
        let mut prev = first;
        for &next in &self.stops[1..count] {
            if t < next[0] {
                let span = next[0] - prev[0];
                let u = if span > 1e-6 {
                    ((t - prev[0]) / span).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                return (prev[1] + (next[1] - prev[1]) * u).clamp(0.0, 1.0);
            }
            prev = next;
        }
        last[1].clamp(0.0, 1.0)
    }
}

/// Sentinel in `Instance::params[3]` on a `Kind::Layer` marker carrying shutter motion blur.
pub const LAYER_MOTION_BLUR_PARAM: f32 = 6.0;

/// Smears shorter than a quarter device pixel are treated as stationary and skip layer isolation.
pub const MIN_MOTION_BLUR_PX: f32 = 0.25;

/// Maximum per-pixel bilinear taps along the shutter vector (covers up to 128 px at <= 2 px step).
pub const MAX_MOTION_BLUR_TAPS: u32 = 64;

#[inline]
fn clamp_velocity_with_len(v: [f32; 2], max_radius: f32) -> ([f32; 2], f32) {
    let raw_len = v[0].hypot(v[1]);
    if !raw_len.is_finite() || raw_len <= 0.0 || max_radius <= 0.0 {
        return ([0.0, 0.0], 0.0);
    }
    if raw_len > max_radius {
        let s = max_radius / raw_len;
        ([v[0] * s, v[1] * s], max_radius)
    } else {
        (v, raw_len)
    }
}

#[inline]
fn eval_affine_velocity(
    pos: [f32; 2],
    pivot: [f32; 2],
    offset: [f32; 2],
    linear: [f32; 4],
) -> [f32; 2] {
    let (qx, qy) = (pos[0] - pivot[0], pos[1] - pivot[1]);
    [
        offset[0] + linear[0] * qx + linear[1] * qy,
        offset[1] + linear[2] * qx + linear[3] * qy,
    ]
}

fn hash_motion_blur_state(
    box_rect: [f32; 4],
    pivot: [f32; 2],
    offset: [f32; 2],
    linear: [f32; 4],
    max_radius: f32,
    smooth_shutter: bool,
    reach_px: [f32; 2],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in box_rect
        .into_iter()
        .chain(pivot)
        .chain(offset)
        .chain(linear)
    {
        h.write_u32(canon_bits(v));
    }
    h.write_u32(canon_bits(max_radius));
    h.write_u8(u8::from(smooth_shutter));
    for v in reach_px {
        h.write_u32(canon_bits(v));
    }
    h.finish()
}

/// Per-layer shutter motion-blur record emitted beside `Runtime::instances`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerMotionBlurDraw {
    pub layer_instance: u32,
    pub box_rect: [f32; 4],
    pub pivot: [f32; 2],
    pub offset: [f32; 2],
    pub linear: [f32; 4],
    pub max_radius: f32,
    pub smooth_shutter: bool,
    pub reach_px: [f32; 2],
    pub state_hash: u64,
}

impl LayerMotionBlurDraw {
    /// Builds a sanitized `LayerMotionBlurDraw`, or returns `None` when the clamped smear across
    /// `box_rect` is below [`MIN_MOTION_BLUR_PX`].
    pub fn new(
        layer_instance: u32,
        box_rect: [f32; 4],
        pivot: [f32; 2],
        offset: [f32; 2],
        linear: [f32; 4],
        max_radius: f32,
        smooth_shutter: bool,
    ) -> Option<Self> {
        let box_rect = box_rect.map(clean_f32);
        let pivot = pivot.map(clean_f32);
        let offset = offset.map(clean_f32);
        let linear = linear.map(clean_f32);
        let max_radius = if max_radius.is_finite() && max_radius > 0.0 {
            max_radius.min(MAX_MOTION_BLUR_RADIUS)
        } else {
            0.0
        };
        if max_radius < MIN_MOTION_BLUR_PX || box_rect[2] <= 0.0 || box_rect[3] <= 0.0 {
            return None;
        }
        let [x, y, w, h] = box_rect;
        let (mut max_len, mut max_vx, mut max_vy) = (0.0f32, 0.0f32, 0.0f32);
        for p in [[x, y], [x + w, y], [x, y + h], [x + w, y + h], pivot] {
            let (v, len) =
                clamp_velocity_with_len(eval_affine_velocity(p, pivot, offset, linear), max_radius);
            max_len = max_len.max(len);
            max_vx = max_vx.max(v[0].abs());
            max_vy = max_vy.max(v[1].abs());
        }
        if max_len < MIN_MOTION_BLUR_PX {
            return None;
        }
        let half_cap = max_radius * 0.5;
        let reach_px = [(max_vx * 0.5).min(half_cap), (max_vy * 0.5).min(half_cap)];
        let state_hash = hash_motion_blur_state(
            box_rect,
            pivot,
            offset,
            linear,
            max_radius,
            smooth_shutter,
            reach_px,
        );
        Some(Self {
            layer_instance,
            box_rect,
            pivot,
            offset,
            linear,
            max_radius,
            smooth_shutter,
            reach_px,
            state_hash,
        })
    }

    /// Composes a parent affine velocity field with a child affine velocity field, rebased onto
    /// `child_pivot`: `v_total(p) = v_parent(p) + v_child(p)`.
    pub fn compose_fields(
        parent_pivot: [f32; 2],
        parent_offset: [f32; 2],
        parent_linear: [f32; 4],
        child_pivot: [f32; 2],
        child_offset: [f32; 2],
        child_linear: [f32; 4],
    ) -> ([f32; 2], [f32; 4]) {
        let parent_at_child =
            eval_affine_velocity(child_pivot, parent_pivot, parent_offset, parent_linear);
        (
            [
                clean_f32(child_offset[0] + parent_at_child[0]),
                clean_f32(child_offset[1] + parent_at_child[1]),
            ],
            [
                clean_f32(child_linear[0] + parent_linear[0]),
                clean_f32(child_linear[1] + parent_linear[1]),
                clean_f32(child_linear[2] + parent_linear[2]),
                clean_f32(child_linear[3] + parent_linear[3]),
            ],
        )
    }

    /// Translates the element box and pivot in device pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.box_rect[0] += dx;
        self.box_rect[1] += dy;
        self.pivot[0] += dx;
        self.pivot[1] += dy;
        self.state_hash = hash_motion_blur_state(
            self.box_rect,
            self.pivot,
            self.offset,
            self.linear,
            self.max_radius,
            self.smooth_shutter,
            self.reach_px,
        );
    }

    #[inline]
    fn velocity_and_len_at(&self, pos: [f32; 2]) -> ([f32; 2], f32) {
        clamp_velocity_with_len(
            eval_affine_velocity(pos, self.pivot, self.offset, self.linear),
            self.max_radius,
        )
    }

    /// Clamped screen-space smear vector `[vx, vy]` in device pixels at `pos`, matching WGSL `fs`.
    pub fn velocity_at(&self, pos: [f32; 2]) -> [f32; 2] {
        self.velocity_and_len_at(pos).0
    }

    /// Adaptive shutter tap count at `pos`, matching WGSL `fs` (`1` when `< MIN_MOTION_BLUR_PX`).
    pub fn tap_count_at(&self, pos: [f32; 2]) -> u32 {
        let (_, len) = self.velocity_and_len_at(pos);
        if len < MIN_MOTION_BLUR_PX {
            1
        } else {
            (len.ceil() as u32).clamp(3, MAX_MOTION_BLUR_TAPS)
        }
    }

    /// Axis-aligned device-pixel bounds `[x0, y0, x1, y1]` reached by the smeared box.
    pub fn smear_bounds(&self) -> [f32; 4] {
        [
            self.box_rect[0] - self.reach_px[0],
            self.box_rect[1] - self.reach_px[1],
            self.box_rect[0] + self.box_rect[2] + self.reach_px[0],
            self.box_rect[1] + self.box_rect[3] + self.reach_px[1],
        ]
    }

    /// Evaluates shutter coverage at `pos` for a solid opaque rectangle occupying `self.box_rect`.
    pub fn eval_box_coverage(&self, pos: [f32; 2]) -> f32 {
        let [x, y, w, h] = self.box_rect;
        let inside = |p: [f32; 2]| -> f32 {
            if p[0] >= x && p[0] < x + w && p[1] >= y && p[1] < y + h {
                1.0
            } else {
                0.0
            }
        };
        let (v, len) = self.velocity_and_len_at(pos);
        if len < MIN_MOTION_BLUR_PX {
            return inside(pos);
        }
        let count = (len.ceil() as u32).clamp(3, MAX_MOTION_BLUR_TAPS);
        let inv_n = 1.0 / (count as f32);
        let (mut acc, mut wsum) = (0.0f32, 0.0f32);
        for k in 0..count {
            let t = ((k as f32) + 0.5) * inv_n - 0.5;
            let sample = inside([pos[0] - t * v[0], pos[1] - t * v[1]]);
            let weight = if self.smooth_shutter {
                0.5 * (1.0 + (std::f32::consts::TAU * t).cos())
            } else {
                1.0
            };
            acc += sample * weight;
            wsum += weight;
        }
        acc / wsum.max(1e-4)
    }
}

/// Sentinel in `Instance::params[3]` on a `Kind::Layer` marker carrying scroll-fade blur.
pub const LAYER_SCROLL_FADE_BLUR_PARAM: f32 = 7.0;

/// Minimum active edge blur standard deviation in device pixels below which strip blur is skipped.
pub const MIN_SCROLL_FADE_BLUR_PX: f32 = 1e-3;

/// Per-edge progressive blur parameters for one side (`0` left, `1` top, `2` right, `3` bottom)
/// of a [`LayerScrollFadeBlurDraw`], in window device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollFadeBlurEdge {
    pub strip_width_px: f32,
    pub sigma_edge_px: f32,
}

impl ScrollFadeBlurEdge {
    /// Returns `true` when this edge has finite positive strip width and blur above threshold.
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
    pub start: u32,
    pub end: u32,
    pub edge_mask: u8,
}

/// Per-viewport progressive scroll-fade blur record emitted beside `Runtime::instances`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerScrollFadeBlurDraw {
    pub layer_instance: u32,
    pub clip_rect: [f32; 4],
    pub edges: [ScrollFadeBlurEdge; 4],
    pub exempt_ranges: Vec<ScrollFadeExemptRange>,
    pub state_hash: u64,
}

fn hash_scroll_fade_state(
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
    /// Builds a sanitized `LayerScrollFadeBlurDraw`, or returns `None` when no edge is active or
    /// `clip_rect` is empty.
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
            let s = clean_f32(src.sigma_edge_px).clamp(0.0, MAX_LAYER_BLUR_SIGMA);
            if w > 0.0 && s > MIN_SCROLL_FADE_BLUR_PX {
                *dst = ScrollFadeBlurEdge {
                    strip_width_px: w,
                    sigma_edge_px: s,
                };
                any = true;
            }
        }
        if !any {
            return None;
        }
        let state_hash = hash_scroll_fade_state(clip_rect, edges, &[]);
        Some(Self {
            layer_instance,
            clip_rect,
            edges,
            exempt_ranges: Vec::new(),
            state_hash,
        })
    }

    /// Recomputes `state_hash` after `exempt_ranges` are finalized on layer close.
    pub fn refresh_hash(&mut self) {
        self.state_hash = hash_scroll_fade_state(self.clip_rect, self.edges, &self.exempt_ranges);
    }

    /// Translates `clip_rect` in device pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let (dx, dy) = (clean_f32(dx), clean_f32(dy));
        self.clip_rect[0] += dx;
        self.clip_rect[1] += dy;
        self.clip_rect[2] += dx;
        self.clip_rect[3] += dy;
        self.refresh_hash();
    }

    /// Shifts `layer_instance` and every half-open `[start, end)` exempt range by `delta` for
    /// insertions at `at`, preserving exclusive-end semantics.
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
    /// window device-pixel coordinate `pos` for `edge` (`0` left, `1` top, `2` right, `3` bottom),
    /// returning `0.0` when `edge >= 4` or the edge is inactive.
    pub fn eval_sigma(&self, edge: usize, pos: [f32; 2]) -> f32 {
        let Some(&e) = self.edges.get(edge) else {
            return 0.0;
        };
        if !e.is_active() {
            return 0.0;
        }
        let dist_inward = match edge {
            0 => pos[0] - self.clip_rect[0],
            1 => pos[1] - self.clip_rect[1],
            2 => self.clip_rect[2] - pos[0],
            3 => self.clip_rect[3] - pos[1],
            _ => return 0.0,
        };
        let d = (1.0 - dist_inward / e.strip_width_px).clamp(0.0, 1.0);
        e.sigma_edge_px * d * d
    }
}

/// Sentinel in `Instance::params[3]` on a `Kind::Layer` marker carrying alpha-cast drop shadows.
pub const LAYER_DROP_SHADOW_PARAM: f32 = 8.0;

/// Maximum alpha-cast drop shadows carried on a single element (`u16` bitmask).
pub const MAX_DROP_SHADOWS: usize = 16;

/// One resolved alpha-cast drop shadow entry in device pixels and target blend-space colour.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DropShadowEntry {
    pub offset_px: [f32; 2],
    pub sigma_px: f32,
    pub color: [f32; 4],
}

impl DropShadowEntry {
    /// Returns the sanitized shadow entry, or `None` when alpha is non-positive or non-finite.
    #[inline]
    pub fn sanitized(self) -> Option<Self> {
        let color = self.color.map(clean_f32);
        if color[3] <= 0.0 {
            return None;
        }
        let offset_px = self.offset_px.map(clean_f32);
        let sigma_px = if self.sigma_px.is_finite() && self.sigma_px > 0.0 {
            self.sigma_px.min(MAX_LAYER_BLUR_SIGMA)
        } else {
            0.0
        };
        Some(Self {
            offset_px,
            sigma_px,
            color,
        })
    }
}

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
        for v in sh
            .offset_px
            .into_iter()
            .chain([sh.sigma_px])
            .chain(sh.color)
        {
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
    pub layer_instance: u32,
    pub box_rect: [f32; 4],
    pub count: u8,
    pub shadows: [DropShadowEntry; MAX_DROP_SHADOWS],
    pub reach_px: [f32; 4],
    pub state_hash: u64,
}

impl LayerDropShadowDraw {
    /// Builds a sanitized `LayerDropShadowDraw`, or returns `None` if no entry has positive alpha.
    pub fn new(layer_instance: u32, box_rect: [f32; 4], raw: &[DropShadowEntry]) -> Option<Self> {
        let box_rect = box_rect.map(clean_f32);
        let mut shadows = [DropShadowEntry::default(); MAX_DROP_SHADOWS];
        let (mut count, mut reach_px) = (0usize, [0.0f32; 4]);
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
        let state_hash =
            hash_drop_shadow_state([box_rect[2], box_rect[3]], count_u8, &shadows, reach_px);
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

    /// Translates the element box in device pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.box_rect[0] = clean_f32(self.box_rect[0] + dx);
        self.box_rect[1] = clean_f32(self.box_rect[1] + dy);
    }

    /// Hashes this draw's box and shadow parameters relative to `origin` (1/64 px quantization
    /// matching `Instance::hash_relative`).
    pub fn hash_relative<H: Hasher>(&self, origin: [f32; 2], h: &mut H) {
        let q = |v: f32| (v * 64.0).round() as i64;
        h.write_i64(q(self.box_rect[0] - origin[0]));
        h.write_i64(q(self.box_rect[1] - origin[1]));
        h.write_i64(q(self.box_rect[2]));
        h.write_i64(q(self.box_rect[3]));
        h.write_u8(self.count);
        for sh in self.entries() {
            for v in sh
                .offset_px
                .into_iter()
                .chain([sh.sigma_px])
                .chain(sh.color)
            {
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

    /// Deduplicates every distinct non-zero blur sigma (up to [`MAX_DROP_SHADOWS`]) and maps each
    /// shadow entry to either `-1` (sharp / `sigma == 0`) or `0..distinct_len`.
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

#[cfg(test)]
#[path = "effects_pod_tests.rs"]
mod effects_pod_tests;
