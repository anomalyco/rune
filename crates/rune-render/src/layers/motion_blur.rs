//! Lazy GPU composite pipeline for directional and affine shutter motion-blurred isolated layers
//! (`El::motion_blur`, `El::live_motion_blur`, `El::live_motion_blur_affine`).
//!
//! Runs directly on the layer's composite quad without touching `shader.wgsl` (so precompiled
//! Metal `.metallib` and DX12 `.dxbc` uber blobs remain fresh) and without allocating an extra
//! scratch texture or render pass. The subtree renders sharp into its tightly bounded layer
//! target; composition expands the quad by the clamped smear reach and integrates premultiplied
//! RGBA along each pixel's affine velocity field `v(p) = linear · (p - pivot) + offset`.

mod gpu;
mod wgsl;

use std::hash::Hasher;
use std::mem::{offset_of, size_of};

use rune_core::BlendMode;

pub use gpu::bind_entries;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub use gpu::motion_blur_abi_hash;
pub(crate) use gpu::compile_wgsl_now;
pub use wgsl::{WGSL, source};

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying shutter motion blur
/// (distinct from `0.0` plain, `1.0` `El::cache`, `2.0` `El::shader`, `3.0` affine, `4.0`
/// linear alpha mask, and `5.0` perspective).
pub const LAYER_MOTION_BLUR_PARAM: f32 = 6.0;

/// Maximum total smear displacement magnitude in device pixels.
pub const MAX_MOTION_BLUR_RADIUS: f32 = 128.0;

/// Smears shorter than a quarter device pixel are treated as stationary and skip layer isolation.
pub const MIN_MOTION_BLUR_PX: f32 = 0.25;

/// Maximum per-pixel bilinear taps along the shutter vector (covers up to 128 px at <= 2 px step).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub const MAX_MOTION_BLUR_TAPS: u32 = 64;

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
fn eval_affine_velocity(pos: [f32; 2], pivot: [f32; 2], offset: [f32; 2], linear: [f32; 4]) -> [f32; 2] {
    let qx = pos[0] - pivot[0];
    let qy = pos[1] - pivot[1];
    [
        offset[0] + linear[0] * qx + linear[1] * qy,
        offset[1] + linear[2] * qx + linear[3] * qy,
    ]
}

#[allow(clippy::too_many_arguments)]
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
    for v in box_rect {
        h.write_u32(canon_bits(v));
    }
    for v in pivot {
        h.write_u32(canon_bits(v));
    }
    for v in offset {
        h.write_u32(canon_bits(v));
    }
    for v in linear {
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
    /// Index of the opening `Kind::Layer` marker in the frame's `Instance` stream.
    pub layer_instance: u32,
    /// Element border box `[x, y, w, h]` in window/local device pixels.
    pub box_rect: [f32; 4],
    /// Affine velocity pivot `[px, py]` in device pixels (about `El::origin`).
    pub pivot: [f32; 2],
    /// Translational smear `[dx, dy]` in device pixels over the open shutter.
    pub offset: [f32; 2],
    /// Row-major 2×2 affine velocity linear term `[a, b, c, d]` (dimensionless over shutter):
    /// `v(p) = offset + [a * q.x + b * q.y, c * q.x + d * q.y]` where `q = p - pivot`.
    pub linear: [f32; 4],
    /// Clamped maximum smear vector length in device pixels (`<= MAX_MOTION_BLUR_RADIUS`).
    pub max_radius: f32,
    /// Whether to weight shutter taps with a raised-cosine window (`true`) or box shutter (`false`).
    pub smooth_shutter: bool,
    /// Half-smear reach `[rx, ry]` in device pixels extending past the sharp box on each side.
    pub reach_px: [f32; 2],
    /// Canonical bitwise hash packed into the opening `Kind::Layer` marker's `uv` so instance
    /// diffing detects every motion-blur change immediately.
    pub state_hash: u64,
}

impl LayerMotionBlurDraw {
    /// Builds a sanitized `LayerMotionBlurDraw`, or returns `None` when the clamped smear across
    /// `box_rect` is below [`MIN_MOTION_BLUR_PX`] (stationary / zero-overhead fast path).
    #[allow(clippy::too_many_arguments)]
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
        let probes = [
            [x, y],
            [x + w, y],
            [x, y + h],
            [x + w, y + h],
            pivot,
        ];
        let mut max_len = 0.0f32;
        let mut max_vx = 0.0f32;
        let mut max_vy = 0.0f32;
        for p in probes {
            let (v, len) = clamp_velocity_with_len(eval_affine_velocity(p, pivot, offset, linear), max_radius);
            if len > max_len {
                max_len = len;
            }
            max_vx = max_vx.max(v[0].abs());
            max_vy = max_vy.max(v[1].abs());
        }
        if max_len < MIN_MOTION_BLUR_PX {
            return None;
        }
        let half_cap = max_radius * 0.5;
        let reach_px = [
            (max_vx * 0.5).min(half_cap),
            (max_vy * 0.5).min(half_cap),
        ];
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
    /// `child_pivot`: `v_total(p) = v_parent(p) + v_child(p)`. Opposite motions (such as text
    /// sliding left inside a window sliding right at the same speed) cancel exactly to zero.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn compose_fields(
        parent_pivot: [f32; 2],
        parent_offset: [f32; 2],
        parent_linear: [f32; 4],
        child_pivot: [f32; 2],
        child_offset: [f32; 2],
        child_linear: [f32; 4],
    ) -> ([f32; 2], [f32; 4]) {
        let parent_at_child = eval_affine_velocity(child_pivot, parent_pivot, parent_offset, parent_linear);
        let offset = [
            clean_f32(child_offset[0] + parent_at_child[0]),
            clean_f32(child_offset[1] + parent_at_child[1]),
        ];
        let linear = [
            clean_f32(child_linear[0] + parent_linear[0]),
            clean_f32(child_linear[1] + parent_linear[1]),
            clean_f32(child_linear[2] + parent_linear[2]),
            clean_f32(child_linear[3] + parent_linear[3]),
        ];
        (offset, linear)
    }

    /// Translates the element box and pivot in device pixels (used by isolated subtree captures).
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

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    fn velocity_and_len_at(&self, pos: [f32; 2]) -> ([f32; 2], f32) {
        clamp_velocity_with_len(eval_affine_velocity(pos, self.pivot, self.offset, self.linear), self.max_radius)
    }

    /// Clamped screen-space smear vector `[vx, vy]` in device pixels at `pos`, matching WGSL `fs`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn velocity_at(&self, pos: [f32; 2]) -> [f32; 2] {
        self.velocity_and_len_at(pos).0
    }

    /// Adaptive shutter tap count at `pos`, matching WGSL `fs` (`1` when `< MIN_MOTION_BLUR_PX`).
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn tap_count_at(&self, pos: [f32; 2]) -> u32 {
        let (_, len) = self.velocity_and_len_at(pos);
        if len < MIN_MOTION_BLUR_PX {
            1
        } else {
            (len.ceil() as u32).clamp(3, MAX_MOTION_BLUR_TAPS)
        }
    }

    /// Axis-aligned device-pixel bounds `[x0, y0, x1, y1]` reached by the smeared box.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn smear_bounds(&self) -> [f32; 4] {
        [
            self.box_rect[0] - self.reach_px[0],
            self.box_rect[1] - self.reach_px[1],
            self.box_rect[0] + self.box_rect[2] + self.reach_px[0],
            self.box_rect[1] + self.box_rect[3] + self.reach_px[1],
        ]
    }

    /// Evaluates shutter coverage at `pos` for a solid opaque rectangle occupying `self.box_rect`,
    /// matching the midpoint quadrature and shutter window used in WGSL `fs`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn eval_box_coverage(&self, pos: [f32; 2]) -> f32 {
        let [x, y, w, h] = self.box_rect;
        let inside = |p: [f32; 2]| -> f32 {
            if p[0] >= x && p[0] < x + w && p[1] >= y && p[1] < y + h { 1.0 } else { 0.0 }
        };
        let (v, len) = self.velocity_and_len_at(pos);
        if len < MIN_MOTION_BLUR_PX {
            return inside(pos);
        }
        let count = (len.ceil() as u32).clamp(3, MAX_MOTION_BLUR_TAPS);
        let inv_n = 1.0 / (count as f32);
        let mut acc = 0.0f32;
        let mut wsum = 0.0f32;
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

    /// Packs this motion-blur record into its 48-byte GPU uniform block.
    pub fn to_uniforms(&self) -> MotionBlurUniforms {
        MotionBlurUniforms {
            pivot_offset: [self.pivot[0], self.pivot[1], self.offset[0], self.offset[1]],
            linear: self.linear,
            bounds_meta: [
                self.reach_px[0],
                self.reach_px[1],
                self.max_radius,
                if self.smooth_shutter { 1.0 } else { 0.0 },
            ],
        }
    }
}

/// GPU uniform block matching `MotionBlurUniforms` in [`WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MotionBlurUniforms {
    /// `[pivot_x, pivot_y, offset_x, offset_y]` in device pixels.
    pub pivot_offset: [f32; 4],
    /// Row-major 2×2 affine velocity linear term `[a, b, c, d]` (dimensionless over shutter).
    pub linear: [f32; 4],
    /// `[reach_x, reach_y, max_radius, smooth_shutter (0.0 or 1.0)]`.
    pub bounds_meta: [f32; 4],
}

const _: () = {
    assert!(size_of::<MotionBlurUniforms>() == 48);
    assert!(offset_of!(MotionBlurUniforms, pivot_offset) == 0);
    assert!(offset_of!(MotionBlurUniforms, linear) == 16);
    assert!(offset_of!(MotionBlurUniforms, bounds_meta) == 32);
};
crate::pod::impl_pod_zeroable!(MotionBlurUniforms { pivot_offset: [f32; 4], linear: [f32; 4], bounds_meta: [f32; 4] });

/// Lazily compiled per-`(format, blend)` composite pipelines and dynamic-offset uniform slab for
/// shutter motion-blurred layers.
pub struct MotionBlurPipelines {
    uber_key: Option<crate::pipelines::cache::UberKey>,
    layout: rune_gpu::PipelineLayout,
    mb_layout: rune_gpu::BindGroupLayout,
    shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    shaders_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    last_built_precompiled: bool,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    stride: u32,
    capacity: usize,
    uniforms: rune_staging::OwnedBuffer,
    pub bind_group: rune_gpu::BindGroup,
}
