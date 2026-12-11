//! Composable 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) vibrancy filter pass for
//! [`super::BackdropBlur`].
//!
//! Plain `BackdropBlur` records (identity `ColorMatrix`, `Instance::params[2] == 0.0`) stay on
//! the precompiled `backdrop_composite.wgsl` fast path with zero extra buffer writes, zero extra
//! bind groups, and unchanged Metal `.metallib` / DX12 `.dxbc` bytecode hashes. Filtered records
//! (`Instance::params[2] == BACKDROP_FILTER_PARAM`) lazily allocate [`BackdropFilterGpu`] and
//! evaluate the exact same straight-sRGB `ColorMatrix` math as `rune_core::ColorMatrix::apply_premul`
//! on the blurred backdrop sample before coverage/tint compositing.
use std::hash::{Hash, Hasher};
use std::mem::{align_of, offset_of, size_of};

use bytemuck::{Pod, Zeroable};

use super::*;

/// Sentinel placed in `Instance::params[2]` on a `Kind::BackdropBlur` record carrying a
/// non-identity 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) vibrancy filter.
pub const BACKDROP_FILTER_PARAM: f32 = 1.0;

/// Per-record 5×4 sRGB colour-matrix filter emitted beside `Runtime::instances` for a
/// `Kind::BackdropBlur` record whose filter is non-identity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropFilterDraw {
    /// Index of the `Kind::BackdropBlur` record in the frame's `Instance` stream.
    pub instance: u32,
    /// Composed 5×4 sRGB colour matrix (always finite and non-identity).
    pub matrix: rune_core::ColorMatrix,
    /// Canonical bitwise hash of `matrix`, packed into `Instance::uv` so instance diffing
    /// detects any filter change automatically.
    pub state_hash: u64,
}

impl BackdropFilterDraw {
    /// Builds a normalized `BackdropFilterDraw` for `instance` and `matrix`.
    #[inline]
    pub fn new(instance: u32, matrix: rune_core::ColorMatrix) -> Self {
        let matrix = matrix.canonicalize();
        let mut h = rune_motion::Fx::default();
        matrix.hash(&mut h);
        Self { instance, matrix, state_hash: h.finish() }
    }
}

/// Uniform block bound at `@group(1) @binding(2)` by [`FILTER_COMPOSITE_WGSL`]:
/// pyramid placement plus the 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) packed as six
/// 16-byte std140/WGSL `vec4<f32>` fields (96 bytes total, fits inside one 256-byte [`SLOT`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct BackdropCompositeUniform {
    /// Where the pyramid sits, in window device pixels: origin `xy`, extent `zw`.
    pub place: [f32; 4],
    /// Row 0 linear weights `[m00, m01, m02, m03]` (R output).
    pub r_row: [f32; 4],
    /// Row 1 linear weights `[m10, m11, m12, m13]` (G output).
    pub g_row: [f32; 4],
    /// Row 2 linear weights `[m20, m21, m22, m23]` (B output).
    pub b_row: [f32; 4],
    /// Row 3 linear weights `[m30, m31, m32, m33]` (A output).
    pub a_row: [f32; 4],
    /// Constant offsets `[m04, m14, m24, m34]`.
    pub bias: [f32; 4],
}

const _: () = {
    assert!(size_of::<BackdropCompositeUniform>() == 96);
    assert!(size_of::<BackdropCompositeUniform>() <= SLOT as usize);
    assert!(align_of::<BackdropCompositeUniform>() <= 16);
    assert!(offset_of!(BackdropCompositeUniform, place) == 0);
    assert!(offset_of!(BackdropCompositeUniform, r_row) == 16);
    assert!(offset_of!(BackdropCompositeUniform, g_row) == 32);
    assert!(offset_of!(BackdropCompositeUniform, b_row) == 48);
    assert!(offset_of!(BackdropCompositeUniform, a_row) == 64);
    assert!(offset_of!(BackdropCompositeUniform, bias) == 80);
};

impl BackdropCompositeUniform {
    /// Packs `place` and a 5×4 row-major [`ColorMatrix`](rune_core::ColorMatrix) into the
    /// std140/WGSL uniform layout.
    #[inline]
    pub fn from_matrix(place: [f32; 4], matrix: rune_core::ColorMatrix) -> Self {
        let m = matrix.to_array();
        Self {
            place,
            r_row: [m[0], m[1], m[2], m[3]],
            g_row: [m[5], m[6], m[7], m[8]],
            b_row: [m[10], m[11], m[12], m[13]],
            a_row: [m[15], m[16], m[17], m[18]],
            bias: [m[4], m[9], m[14], m[19]],
        }
    }

    /// Returns `true` when row 3 leaves alpha unchanged (`a' == a`), so an opaque target can
    /// composite in a single `SourceOver` draw instead of `erase + add`.
    #[inline]
    pub fn preserves_alpha(&self) -> bool {
        self.a_row == [0.0, 0.0, 0.0, 1.0] && self.bias[3] == 0.0
    }
}

/// Filtered backdrop composite shader body appended to `clip.wgsl` (`CLIP_WGSL`).
///
/// Mirrors `backdrop_composite.wgsl` identically for vertex clipping, rounded-rect coverage, and
/// pyramid UV sampling, then evaluates the 5×4 straight-sRGB [`ColorMatrix`] in
/// [`BackdropCompositeUniform`] on the blurred backdrop sample (matching
/// `rune_core::ColorMatrix::apply_premul`) before multiplying by coverage.
pub const FILTER_COMPOSITE_WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var blurred: texture_2d<f32>;
@group(1) @binding(1) var smp: sampler;

struct BackdropCompositeUniform {
    place: vec4<f32>,
    r_row: vec4<f32>,
    g_row: vec4<f32>,
    b_row: vec4<f32>,
    a_row: vec4<f32>,
    bias: vec4<f32>,
};
@group(1) @binding(2) var<uniform> u: BackdropCompositeUniform;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) alpha: f32,
    @location(3) @interpolate(flat) clip: vec4<f32>,
    @location(4) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    var lo = i.rect.xy - vec2<f32>(1.0);
    var hi = lo + (i.rect.zw + vec2<f32>(2.0));
    let clip_finite = all((bitcast<vec4<u32>>(i.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    if (clip_finite && quad_finite) {
        if (i.clip.z <= i.clip.x || i.clip.w <= i.clip.y) {
            hi = lo;
        } else {
            lo = max(lo, i.clip.xy - vec2<f32>(1.0));
            hi = min(hi, i.clip.zw + vec2<f32>(1.0));
            if (hi.x <= lo.x || hi.y <= lo.y) {
                hi = lo;
            }
        }
    }
    let p = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = p - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.alpha = i.fill.a;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn srgb_encode_pos(v: vec3<f32>) -> vec3<f32> {
    let a = max(v, vec3<f32>(0.0));
    return select(
        1.055 * pow(max(a, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.4)) - 0.055,
        a * 12.92,
        a <= vec3<f32>(0.0031308),
    );
}

fn extended_srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let mag = srgb_encode_pos(abs(x));
    return select(mag, -mag, x < vec3<f32>(0.0));
}

fn srgb_decode(x: vec3<f32>) -> vec3<f32> {
    let v = max(x, vec3<f32>(0.0));
    return select(
        pow((v + 0.055) / 1.055, vec3<f32>(2.4)),
        v / 12.92,
        v <= vec3<f32>(0.04045),
    );
}

fn apply_color_matrix_premul(c: vec4<f32>, srgb: bool) -> vec4<f32> {
    let a = c.w;
    if (a <= 1e-6) {
        if (u.bias.w <= 0.0) {
            return vec4<f32>(0.0);
        }
        let res = clamp(u.bias, vec4<f32>(0.0), vec4<f32>(1.0));
        let oa = res.w;
        if (srgb) {
            return vec4<f32>(res.xyz * oa, oa);
        }
        return vec4<f32>(srgb_decode(res.xyz) * oa, oa);
    }
    let inv_a = 1.0 / a;
    let unpremul = c.xyz * inv_a;
    var straight: vec4<f32>;
    if (srgb) {
        straight = vec4<f32>(unpremul, clamp(a, 0.0, 1.0));
    } else {
        straight = vec4<f32>(extended_srgb_encode(unpremul), clamp(a, 0.0, 1.0));
    }
    let filtered = clamp(
        vec4<f32>(
            dot(u.r_row, straight),
            dot(u.g_row, straight),
            dot(u.b_row, straight),
            dot(u.a_row, straight),
        ) + u.bias,
        vec4<f32>(0.0),
        vec4<f32>(1.0),
    );
    let oa = filtered.w;
    if (srgb) {
        return vec4<f32>(filtered.xyz * oa, oa);
    }
    return vec4<f32>(srgb_decode(filtered.xyz) * oa, oa);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let half = i.rect.zw * 0.5;
    let d = sd_rounded(screen - (i.rect.xy + half), half, i.radii);
    let cov = clamp(0.5 - d, 0.0, 1.0) * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * i.alpha;
    let raw = textureSampleLevel(blurred, smp, (screen - u.place.xy) / u.place.zw, 0.0);
    let col = apply_color_matrix_premul(raw, g.flags.x > 0.5);
    return col * cov;
}
"#;

/// Full filtered composite shader: `clip.wgsl` followed by [`FILTER_COMPOSITE_WGSL`].
pub fn filter_composite_wgsl() -> String {
    [CLIP_WGSL, "\n", FILTER_COMPOSITE_WGSL].concat()
}

/// Format-specialized `SourceOver` and `Add` pipelines for filtered backdrop compositing.
pub struct FilterPipelines {
    pub source_over: wgpu::RenderPipeline,
    pub add: wgpu::RenderPipeline,
}

/// Lazily allocated GPU state for filtered `BackdropBlur` records (never allocated on frames that
/// use only plain identity `BackdropBlur`).
pub struct BackdropFilterGpu {
    pub bind_layout: wgpu::BindGroupLayout,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub shader: Option<crate::dxbc::TrackedShader>,
    pub composites: Vec<(wgpu::TextureFormat, FilterPipelines)>,
    pub uniforms: wgpu::Buffer,
    pub capacity: usize,
    pub result: Option<wgpu::BindGroup>,
    pub result_pyramid_gen: u64,
    pub scratch: Vec<u8>,
}

impl BackdropFilterGpu {
    pub fn new(device: &wgpu::Device, uber: &wgpu::BindGroupLayout) -> Self {
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blur filter"),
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
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(size_of::<BackdropCompositeUniform>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop blur filter composite"),
            bind_group_layouts: &[Some(uber), Some(&bind_layout)],
            immediate_size: 0,
        });
        let capacity = MAX_BACKDROP_BLURS;
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur filter uniforms"),
            size: capacity as u64 * SLOT,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            bind_layout,
            pipeline_layout,
            shader: None,
            composites: Vec::new(),
            uniforms,
            capacity,
            result: None,
            result_pyramid_gen: 0,
            scratch: Vec::new(),
        }
    }

    pub fn ensure_composite(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.composites.iter().any(|(f, _)| *f == format) {
            return;
        }
        let shader = self.shader.get_or_insert_with(|| {
            let wgsl = filter_composite_wgsl();
            crate::dxbc::TrackedShader::from_wgsl(device, Some("backdrop blur filter composite"), &wgsl)
        });
        let pipeline_layout = &self.pipeline_layout;
        let pipelines = shader.with_module(|shader| {
            let make_one = |label: &'static str, blend: wgpu::BlendState| {
                crate::pipelines::fullscreen::fullscreen_pipeline(
                    device,
                    crate::pipelines::fullscreen::FullscreenPipeline::new(
                        label,
                        pipeline_layout,
                        shader,
                        shader,
                        format,
                    )
                    .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
                    .blend(blend),
                )
            };
            FilterPipelines {
                source_over: make_one("backdrop blur filter composite", crate::blend_state(Blend::SourceOver)),
                add: make_one("backdrop blur filter composite add", super::pipelines::ADD_BLEND),
            }
        });
        self.composites.push((format, pipelines));
    }

    pub fn ensure_capacity(&mut self, device: &wgpu::Device, count: usize) -> usize {
        if count <= self.capacity {
            return self.capacity;
        }
        let max_cap = (device.limits().max_buffer_size.min(u32::MAX as u64) / SLOT) as usize;
        let target = count
            .checked_next_power_of_two()
            .unwrap_or(usize::MAX)
            .max(MAX_BACKDROP_BLURS)
            .min(max_cap)
            .max(self.capacity);
        if target <= self.capacity {
            return self.capacity;
        }
        self.uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur filter uniforms"),
            size: target as u64 * SLOT,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.capacity = target;
        self.result = None;
        self.result_pyramid_gen = 0;
        self.capacity
    }

    pub fn ensure_result(
        &mut self,
        device: &wgpu::Device,
        pyramid_gen: u64,
        up0: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
    ) {
        if self.result.is_some() && self.result_pyramid_gen == pyramid_gen {
            return;
        }
        self.result = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop blur filter result"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(up0) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniforms,
                        offset: 0,
                        size: wgpu::BufferSize::new(size_of::<BackdropCompositeUniform>() as u64),
                    }),
                },
            ],
        }));
        self.result_pyramid_gen = pyramid_gen;
    }

    pub fn drop_result(&mut self) {
        self.result = None;
        self.result_pyramid_gen = 0;
        self.scratch = Vec::new();
    }
}
