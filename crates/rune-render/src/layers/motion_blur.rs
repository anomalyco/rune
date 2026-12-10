//! Lazy GPU composite pipeline for directional and affine shutter motion-blurred isolated layers
//! (`El::motion_blur`, `El::live_motion_blur`, `El::live_motion_blur_affine`).
//!
//! Runs directly on the layer's composite quad without touching `shader.wgsl` (so precompiled
//! Metal `.metallib` and DX12 `.dxbc` uber blobs remain fresh) and without allocating an extra
//! scratch texture or render pass. The subtree renders sharp into its tightly bounded layer
//! target; composition expands the quad by the clamped smear reach and integrates premultiplied
//! RGBA along each pixel's affine velocity field `v(p) = linear · (p - pivot) + offset`.
use std::hash::Hasher;
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use super::plan::Planned;
use super::*;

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
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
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

/// Vertex + fragment shader body appended to `clip.wgsl` (`uber_wgsl::CLIP`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Target::composite`) and vertex buffer 0
/// (`Instance`, 128 bytes) with the uber shader; group 1 binding 0 holds the dynamic-offset
/// `MotionBlurUniforms` block. Integrates premultiplied RGBA taps along the local clamped affine
/// velocity field over the centered shutter `[-0.5, +0.5]`, preserving the premultiplied
/// invariant (`rgb <= a`) in both sRGB and linear blend modes.
pub const WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct MotionBlurUniforms {
    pivot_offset: vec4<f32>,
    linear: vec4<f32>,
    bounds_meta: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var<uniform> mb: MotionBlurUniforms;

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
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) params: vec4<f32>,
    @location(4) @interpolate(flat) uv: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    @location(6) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let pad = mb.bounds_meta.xy + vec2<f32>(1.0);
    let lo = i.rect.xy - pad;
    let hi = i.rect.xy + i.rect.zw + pad;
    let screen = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn mb_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn mb_texel(t: vec2<i32>, size: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (any(t < vec2<i32>(0)) || any(t >= vec2<i32>(size))) { return vec4<f32>(0.0); }
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

fn mb_sample(p: vec2<f32>, span: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (p.x <= -0.5 || p.y <= -0.5 || p.x >= span.x + 0.5 || p.y >= span.y + 0.5) {
        return vec4<f32>(0.0);
    }
    let local = p - vec2<f32>(0.5);
    let base = floor(local);
    let f = local - base;
    let t0 = vec2<i32>(base);
    return mix(
        mix(mb_texel(t0, span, clamp_unit), mb_texel(t0 + vec2<i32>(1, 0), span, clamp_unit), f.x),
        mix(mb_texel(t0 + vec2<i32>(0, 1), span, clamp_unit), mb_texel(t0 + vec2<i32>(1, 1), span, clamp_unit), f.x),
        f.y,
    );
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let mask_a = i.fill.a
        * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw)
        * mb_hole_alpha(screen, i.radii);
    if (mask_a <= 0.0) {
        discard;
    }
    let q = screen - mb.pivot_offset.xy;
    var v = mb.pivot_offset.zw + vec2<f32>(
        mb.linear.x * q.x + mb.linear.y * q.y,
        mb.linear.z * q.x + mb.linear.w * q.y,
    );
    let max_r = mb.bounds_meta.z;
    let raw_len = length(v);
    let clamped_len = min(raw_len, max_r);
    if (raw_len > max_r && raw_len > 1e-6) {
        v = v * (max_r / raw_len);
    }
    let scaled = i.uv.z > 0.0 && i.uv.w > 0.0 && i.rect.z > 0.0 && i.rect.w > 0.0;
    let span = select(i.rect.zw, i.uv.zw, scaled);
    let additive = i.params.x == 1.0;

    var color = vec4<f32>(0.0);
    if (clamped_len < 0.25) {
        var p = screen - i.rect.xy;
        if (scaled) {
            p = p * span / i.rect.zw;
        }
        color = mb_sample(p, span, additive);
    } else {
        let count = clamp(u32(ceil(clamped_len)), 3u, 64u);
        let smooth_win = mb.bounds_meta.w > 0.5;
        let inv_n = 1.0 / f32(count);
        var acc = vec4<f32>(0.0);
        var wsum = 0.0;
        for (var k = 0u; k < 64u; k = k + 1u) {
            if (k >= count) { break; }
            let t = (f32(k) + 0.5) * inv_n - 0.5;
            let sample_screen = screen - t * v;
            var p = sample_screen - i.rect.xy;
            if (scaled) {
                p = p * span / i.rect.zw;
            }
            let s = mb_sample(p, span, additive);
            let w = select(1.0, 0.5 * (1.0 + cos(6.2831853 * t)), smooth_win);
            acc = acc + s * w;
            wsum = wsum + w;
        }
        color = acc / max(wsum, 1e-4);
    }
    return color * mask_a;
}
"#;

/// Complete WGSL source (`clip.wgsl` + [`WGSL`]) compiled for shutter motion-blur layer composites.
pub fn source() -> String {
    format!("{}\n{WGSL}", super::super::uber_wgsl::CLIP)
}

fn make_uniform_slab(
    device: &wgpu::Device,
    mb_layout: &wgpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let bytes = u64::from(stride) * (capacity.max(1) as u64);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("motion blur uniforms"),
        size: bytes,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("motion blur uniforms"),
        layout: mb_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<MotionBlurUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

/// Lazily compiled per-`(format, blend)` composite pipelines and dynamic-offset uniform slab for
/// shutter motion-blurred layers.
pub struct MotionBlurPipelines {
    layout: wgpu::PipelineLayout,
    mb_layout: wgpu::BindGroupLayout,
    shader: Option<wgpu::ShaderModule>,
    entries: Vec<(wgpu::TextureFormat, BlendMode, wgpu::RenderPipeline)>,
    stride: u32,
    capacity: usize,
    uniforms: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
}

impl MotionBlurPipelines {
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn new(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout) -> Self {
        let mb_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("motion blur bind layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size_of::<MotionBlurUniforms>() as u64),
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("motion blur layer composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&mb_layout)],
            immediate_size: 0,
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = (size_of::<MotionBlurUniforms>() as u32).next_multiple_of(align);
        let capacity = 8;
        let (uniforms, bind_group) = make_uniform_slab(device, &mb_layout, stride, capacity);
        Self { layout, mb_layout, shader: None, entries: Vec::new(), stride, capacity, uniforms, bind_group }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_module(&self) -> bool {
        self.shader.is_some()
    }

    pub fn ensure(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, blend: BlendMode) {
        if self.entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        let shader: &wgpu::ShaderModule = self.shader.get_or_insert_with(|| {
            let wgsl = source();
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("motion blur layer composite"),
                source: wgpu::ShaderSource::Wgsl(wgsl.into()),
            })
        });
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("motion blur layer composite"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(super::super::metallib::uber_vertex_layout())],
            },
            primitive: super::super::metallib::uber_primitive(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(super::super::blend_mode_state(blend)),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: pipeline_cache.as_deref(),
        });
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        // At most `BlendMode::COUNT` distinct modes: dedup on the stack in first-seen order.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure(device, format, mode);
        }
    }

    fn upload(
        &mut self,
        device: &wgpu::Device,
        staging: &rune_staging::Staging,
        blurs: &[LayerMotionBlurDraw],
    ) {
        if blurs.is_empty() {
            return;
        }
        if blurs.len() > self.capacity {
            let new_cap = blurs.len().next_power_of_two();
            let (uniforms, bind_group) = make_uniform_slab(device, &self.mb_layout, self.stride, new_cap);
            self.uniforms = uniforms;
            self.bind_group = bind_group;
            self.capacity = new_cap;
        }
        for (idx, draw) in blurs.iter().enumerate() {
            let u = draw.to_uniforms();
            let offset = u64::from(self.stride) * (idx as u64);
            staging.write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&u));
        }
    }

    #[inline]
    pub fn get(&self, format: wgpu::TextureFormat, blend: BlendMode) -> Option<&wgpu::RenderPipeline> {
        self.entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }

    #[inline]
    pub fn dynamic_offset(&self, mb_idx: usize) -> u32 {
        (mb_idx as u32) * self.stride
    }
}

impl Renderer {
    /// Ensures the lazy motion-blur composite pipeline exists for every active target format when
    /// the current frame contains at least one visible motion-blurred layer.
    pub fn ensure_motion_blur_layer_pipelines(&mut self, device: &wgpu::Device, plus_lighter: bool) {
        // Runs every frame with an isolated layer: dedup the (at most `BlendMode::COUNT`) modes
        // on the stack in first-seen order instead of allocating a `Vec`.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 0;
        let mut has_mb = false;
        for l in &self.layers.plan {
            if l.planned != Planned::Hidden && l.motion_blur.is_some() {
                has_mb = true;
                if !modes[..len].contains(&l.blend_mode) {
                    modes[len] = l.blend_mode;
                    len += 1;
                }
            }
        }
        if !has_mb {
            return;
        }
        if !modes[..len].contains(&BlendMode::Normal) {
            modes[len] = BlendMode::Normal;
            len += 1;
        }
        if plus_lighter && !modes[..len].contains(&BlendMode::PlusLighter) {
            modes[len] = BlendMode::PlusLighter;
            len += 1;
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let cache = self
            .layers
            .motion_blur
            .get_or_insert_with(|| MotionBlurPipelines::new(device, &self.bind_layout));
        for &mode in &modes[..len] {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure(device, fmt, mode);
            }
        }
    }

    /// Uploads uniform blocks for this frame's pending motion-blur draws when the cache is active.
    pub fn upload_layer_motion_blurs(&mut self, device: &wgpu::Device, staging: &rune_staging::Staging) {
        if let Some(cache) = self.layers.motion_blur.as_mut()
            && self.layers.plan.iter().any(|l| l.motion_blur.is_some())
        {
            cache.upload(device, staging, &self.layers.pending_motion_blurs);
        }
    }

    /// Composites a motion-blurred isolated layer into `pass` using `MotionBlurPipelines`.
    pub fn draw_motion_blur_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: wgpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        mb_idx: usize,
    ) {
        let Some(cache) = self.layers.motion_blur.as_ref() else {
            debug_assert!(false, "prepared motion blur layer composite cache");
            return;
        };
        let Some(pipeline) = cache.get(format, blend) else {
            debug_assert!(false, "prepared motion blur layer composite pipeline");
            return;
        };
        let Some(quad) = self.layers.slabs.quad_slice(target.slab_slot.index()) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &target.composite, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(mb_idx)]);
        pass.set_vertex_buffer(0, quad);
        pass.draw(0..4, 0..1);
    }
}
